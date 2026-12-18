use crate::{asset_stash as stash, binary_conflicts::resolve_batch, workflows as w};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

#[test]
fn batch_audit_conflict_preview_and_resolution_keep_per_file_recovery() {
    let f = Fixture::new();
    let root = f.root();
    let files: Vec<_> = (0..24)
        .map(|index| format!("batch-{index:02} @.txt"))
        .collect();
    let targets: Vec<_> = files.iter().map(|file| w::target(file)).collect();
    for file in &files {
        fs::write(root.join(file), "base\n").unwrap();
    }
    let mut args = vec!["add", "--"];
    args.extend(targets.iter().map(String::as_str));
    f.svn(Some(&f.dev), &args);
    f.svn(Some(&f.dev), &["commit", "-m", "seed conflict batch"]);
    let observer = f.temp.join("observer");
    let observer = observer.to_str().unwrap();
    let branch = format!("{}/dev", f.url);
    f.svn(None, &["checkout", &branch, observer]);
    for file in &files {
        fs::write(Path::new(observer).join(file), "incoming\n").unwrap();
        fs::write(root.join(file), "local\n").unwrap();
    }
    fs::write(root.join("unrelated.txt"), "keep local\n").unwrap();
    f.svn(Some(observer), &["commit", "-m", "incoming conflict batch"]);
    f.svn(Some(&f.dev), &["update", "--accept", "postpone"]);
    runtime().block_on(async {
        let measure = |phase, started: std::time::Instant| {
            let commands = crate::svn::take_commands(&f.dev);
            eprintln!(
                "audit {phase}: {} commands in {:.1} ms",
                commands.len(),
                started.elapsed().as_secs_f64() * 1000.
            );
            commands
        };
        crate::svn::capture_commands(&f.dev);
        let started = std::time::Instant::now();
        for file in &files {
            assert_eq!(
                w::repository_conflict_detail(f.dev.clone(), file.clone())
                    .await
                    .unwrap()
                    .conflict
                    .unwrap()
                    .kind,
                "content"
            );
        }
        assert_eq!(measure("single_conflict_details", started).len(), 96);
        crate::svn::capture_commands(&f.dev);
        let started = std::time::Instant::now();
        let details = w::repository_conflict_details(f.dev.clone(), files.clone())
            .await
            .unwrap();
        assert_eq!(details.conflicts.len(), files.len());
        assert!(details.failures.is_empty());
        assert_eq!(measure("batched_conflict_details", started).len(), 3);
        let data = f.temp.join("data");
        crate::svn::capture_commands(&f.dev);
        let started = std::time::Instant::now();
        let outcome =
            w::resolve_selected(&data, &f.dev, &files, "theirs-full", &details.identity.url)
                .await
                .unwrap();
        let commands = measure("manual_resolution", started);
        assert_eq!(outcome.resolved, files);
        assert!(outcome.failures.is_empty());
        assert_eq!(
            commands.iter().filter(|args| args[0] == "resolve").count(),
            1
        );
        assert_eq!(
            commands.iter().filter(|args| args[0] == "proplist").count(),
            1
        );
        assert_eq!(
            fs::read_dir(data.join("recovery")).unwrap().count(),
            files.len()
        );
        for file in &files {
            assert_eq!(fs::read(root.join(file)).unwrap(), b"incoming\n");
        }
        assert_eq!(
            fs::read(root.join("unrelated.txt")).unwrap(),
            b"keep local\n"
        );
    });
}

#[test]
fn batch_audit_cleanup_patch_and_missing_targets_share_queries() {
    let f = Fixture::new();
    let root = f.root();
    let names: Vec<_> = (0..24)
        .map(|index| format!("edit {index:02}@.txt"))
        .collect();
    let targets: Vec<_> = names.iter().map(|file| w::target(file)).collect();
    let mut args = vec!["add", "--"];
    args.extend(targets.iter().map(String::as_str));
    for file in &names {
        fs::write(root.join(file), "base\n").unwrap();
    }
    f.svn(Some(&f.dev), &args);
    f.svn(Some(&f.dev), &["commit", "-m", "seed patches"]);
    let loose = root.join("scratch");
    fs::create_dir(&loose).unwrap();
    for file in &names {
        fs::write(root.join(file), "patch content\n").unwrap();
        fs::write(loose.join(file), "scratch data\n").unwrap();
    }
    fs::write(root.join("text.txt"), "exclude from the patch\n").unwrap();
    let unusual = "literal @ name.txt";
    fs::write(root.join(unusual), "old\n").unwrap();
    f.svn(Some(&f.dev), &["add", "--", &w::target(unusual)]);
    f.svn(
        Some(&f.dev),
        &[
            "commit",
            "-m",
            "escaped filename",
            "--",
            &w::target(unusual),
        ],
    );
    fs::write(root.join(unusual), "new\n").unwrap();
    runtime().block_on(async {
        let info = w::identity(&f.dev).await.unwrap();
        let measure = |phase, started: std::time::Instant| {
            let commands = crate::svn::take_commands(&f.dev);
            eprintln!(
                "audit {phase}: {} commands in {:.1} ms",
                commands.len(),
                started.elapsed().as_secs_f64() * 1000.
            );
            commands
        };
        let patch = f.temp.join("changes.patch");
        crate::svn::capture_commands(&f.dev);
        let started = std::time::Instant::now();
        crate::file_actions::export_patch(&f.dev, &names, &patch, &info.url)
            .await
            .unwrap();
        let commands = measure("patch_export", started);
        assert_eq!(commands.iter().filter(|args| args[0] == "diff").count(), 1);
        let text = fs::read_to_string(&patch).unwrap();
        assert_eq!(
            text.lines()
                .filter(|line| line.starts_with("Index: "))
                .count(),
            names.len()
        );
        assert!(!text.contains("exclude from the patch"));
        let escaped = f.temp.join("escaped.patch");
        crate::file_actions::export_patch(&f.dev, &[unusual.into()], &escaped, &info.url)
            .await
            .unwrap();
        let text = fs::read_to_string(escaped).unwrap();
        assert!(
            text.contains("Index: literal @ name.txt") && text.contains("+new"),
            "{text}"
        );

        crate::svn::capture_commands(&f.dev);
        let started = std::time::Instant::now();
        let selection = crate::discard::preview_local_cleanup(
            f.dev.clone(),
            info.url.clone(),
            vec!["scratch".into()],
        )
        .await
        .unwrap();
        let cleared = crate::discard::execute(&selection.id).await.unwrap();
        let commands = measure("cleanup_preview_and_execute", started);
        assert!(cleared.error.is_none(), "{:?}", cleared.error);
        assert_eq!(cleared.completed_paths.len(), names.len() + 1);
        assert!(!loose.exists());
        assert!(commands.len() < 14, "{commands:?}");

        for file in &names {
            fs::remove_file(root.join(file)).unwrap();
        }
        crate::svn::capture_commands(&f.dev);
        let started = std::time::Instant::now();
        let statuses = crate::svn::selection_status(&f.dev, &names).await.unwrap();
        let commands = measure("missing_target_preflight", started);
        assert_eq!(
            statuses
                .iter()
                .filter(|row| row.status_code == "missing")
                .count(),
            names.len()
        );
        assert_eq!(commands.iter().filter(|args| args[0] == "info").count(), 1);
        assert_eq!(
            fs::read(root.join("text.txt")).unwrap(),
            b"exclude from the patch\n"
        );
    });
}

pub(crate) struct Fixture {
    pub(crate) temp: PathBuf,
    pub(crate) url: String,
    pub(crate) dev: String,
    publish: String,
}

#[test]
fn application_update_preserves_revision_selection_and_sparse_checkout() {
    let f = Fixture::new();
    let url = format!("{}/dev", f.url);
    let named = "Update @ sample.txt";
    let target = w::target(named);
    fs::write(f.root().join(named), "first revision").unwrap();
    f.svn(Some(&f.dev), &["add", "--", &target]);
    f.svn(Some(&f.dev), &["commit", "-m", "add revision fixture"]);
    f.svn(Some(&f.dev), &["update"]);
    let pinned = f
        .svn(Some(&f.dev), &["info", "--show-item", "revision", "."])
        .trim()
        .parse::<u64>()
        .unwrap();
    let observer = f
        .temp
        .join("update-observer")
        .to_string_lossy()
        .into_owned();
    f.svn(None, &["checkout", &url, &observer]);
    f.svn(
        Some(&f.dev),
        &["propset", "svn:externals", "^/publish External", "."],
    );
    fs::write(f.root().join(named), "second revision").unwrap();
    fs::write(f.root().join("text.txt"), "latest text").unwrap();
    f.svn(Some(&f.dev), &["commit", "-m", "change both files"]);
    runtime().block_on(async {
        assert!(
            crate::svn_update(observer.clone(), None, None, None)
                .await
                .unwrap()
                .success
        );
        assert_eq!(
            fs::read_to_string(Path::new(&observer).join(named)).unwrap(),
            "second revision"
        );
        assert_eq!(
            fs::read_to_string(Path::new(&observer).join("text.txt")).unwrap(),
            "latest text"
        );
        assert!(
            crate::svn_update(observer.clone(), Some(pinned), Some(url.clone()), None)
                .await
                .unwrap()
                .success
        );
        assert_eq!(
            fs::read_to_string(Path::new(&observer).join(named)).unwrap(),
            "first revision"
        );
        assert_eq!(
            fs::read_to_string(Path::new(&observer).join("text.txt")).unwrap(),
            "base\n"
        );
        let sparse = f.temp.join("sparse-checkout");
        crate::svn::checkout(&url, sparse.to_str().unwrap(), None, Some("empty"), true)
            .await
            .unwrap();
        assert!(!sparse.join(named).exists());
        assert!(!sparse.join("External").exists());
        assert_eq!(
            w::identity(sparse.to_str().unwrap()).await.unwrap().depth,
            "empty"
        );
        let full = f.temp.join("checkout-without-externals");
        crate::svn::checkout(&url, full.to_str().unwrap(), None, Some("infinity"), true)
            .await
            .unwrap();
        assert!(full.join(named).exists());
        assert!(!full.join("External").exists());
    });
}

#[test]
fn local_cleanup_previews_ignored_files_and_revalidates_before_removing() {
    let f = Fixture::new();
    let url = format!("{}/dev", f.url);
    let root = f.root();
    fs::create_dir(root.join("Scratch")).unwrap();
    fs::write(root.join("Scratch/cache.dat"), "cache").unwrap();
    f.svn(Some(&f.dev), &["propset", "svn:ignore", "Scratch", "."]);
    runtime().block_on(async {
        let preview = || {
            crate::discard::preview_local_cleanup(
                f.dev.clone(),
                url.clone(),
                vec!["Scratch".into()],
            )
        };
        let plan = preview().await.unwrap();
        assert!(plan
            .nodes
            .iter()
            .any(|node| node.path == "Scratch/cache.dat"));
        assert!(crate::discard::preview_local_cleanup(
            f.dev.clone(),
            url.clone(),
            vec!["text.txt".into()]
        )
        .await
        .is_err());
        fs::write(root.join("Scratch/cache.dat"), "changed since preview").unwrap();
        assert!(crate::discard::execute(&plan.id).await.is_err());
        assert!(root.join("Scratch/cache.dat").exists());
        let result = crate::discard::execute(&preview().await.unwrap().id)
            .await
            .unwrap();
        assert!(result.error.is_none(), "{:?}", result.error);
        assert!(!root.join("Scratch").exists());
        assert_eq!(fs::read_to_string(root.join("text.txt")).unwrap(), "base\n");
        assert!(w::local_status(&f.dev, false)
            .await
            .unwrap()
            .iter()
            .any(|row| row.path == "." && row.prop_status == "modified"));
    });
}

#[test]
fn svn_tools_schedule_local_operations_and_respect_working_copy_boundaries() {
    use crate::svn_tools::{run, Action};
    let f = Fixture::new();
    let url = format!("{}/dev", f.url);
    f.seed_directory();
    let root = f.root();
    let input = || "text.txt".to_owned();
    runtime().block_on(async {
        let run = |action| run(&f.dev, &url, action);
        let info = run(Action::Info { target: input() }).await.unwrap();
        assert!(info.contains("text.txt"));
        run(Action::SetProperty {
            target: input(),
            name: "demo-property".into(),
            value: "--flag\n下一行".into(),
        })
        .await
        .unwrap();
        assert!(run(Action::Properties { target: input() })
            .await
            .unwrap()
            .contains("--flag"));
        run(Action::DeleteProperty {
            target: input(),
            name: "demo-property".into(),
        })
        .await
        .unwrap();
        assert!(!run(Action::Properties { target: input() })
            .await
            .unwrap()
            .contains("demo-property"));
        run(Action::Changelist {
            target: input(),
            name: "Desktop test".into(),
        })
        .await
        .unwrap();
        assert!(f
            .svn(Some(&f.dev), &["status", "--verbose", "--", "text.txt"])
            .contains("Desktop test"));
        run(Action::RemoveChangelist { target: input() })
            .await
            .unwrap();
        assert!(!f
            .svn(Some(&f.dev), &["status", "--verbose", "--", "text.txt"])
            .contains("Desktop test"));
        run(Action::Lock {
            target: input(),
            message: "isolated lock".into(),
        })
        .await
        .unwrap();
        assert!(run(Action::Info { target: input() })
            .await
            .unwrap()
            .contains("isolated lock"));
        assert!(run(Action::RemoteStatus { target: input() })
            .await
            .unwrap()
            .contains("text.txt"));
        run(Action::Unlock { target: input() }).await.unwrap();
        assert!(!run(Action::Info { target: input() })
            .await
            .unwrap()
            .contains("isolated lock"));
        fs::write(root.join("new @& file.txt"), "new").unwrap();
        run(Action::Add {
            target: "new @& file.txt".into(),
        })
        .await
        .unwrap();
        run(Action::Mkdir {
            target: "new-folder".into(),
        })
        .await
        .unwrap();
        run(Action::Copy {
            target: input(),
            destination: "new-folder/copy.txt".into(),
        })
        .await
        .unwrap();
        run(Action::Move {
            target: "delete.txt".into(),
            destination: "renamed.txt".into(),
        })
        .await
        .unwrap();
        run(Action::Delete {
            target: "asset.uasset".into(),
        })
        .await
        .unwrap();
        assert!(
            root.join("asset.uasset").is_file(),
            "delete should keep local bytes"
        );
        let changes = w::local_status(&f.dev, false).await.unwrap();
        let item = |path: &str| changes.iter().find(|entry| entry.path == path).unwrap();
        assert_eq!(item("asset.uasset").status_code, "deleted");
        assert_eq!(item("new @& file.txt").status_code, "added");
        assert_eq!(item("delete.txt").status_code, "deleted");
        assert!(item("renamed.txt").history);
        assert!(item("new-folder/copy.txt").history);
        assert!(run(Action::Move {
            target: input(),
            destination: "new-folder".into()
        })
        .await
        .is_err());
        assert!(run(Action::Delete { target: ".".into() }).await.is_err());
        assert!(run(Action::Mkdir {
            target: "../outside".into()
        })
        .await
        .is_err());
        assert!(crate::svn_tools::run(
            &f.dev,
            "file:///wrong-branch",
            Action::Delete { target: input() }
        )
        .await
        .is_err());
        assert_eq!(fs::read(root.join("text.txt")).unwrap(), b"base\n");
        run(Action::Cleanup).await.unwrap();
        let submitted = crate::svn::commit_selection(
            &f.dev,
            "submit renamed file",
            &["delete.txt".into(), "renamed.txt".into()],
            Some(&url),
            false,
        )
        .await
        .unwrap();
        assert!(submitted.success, "{submitted:?}");
        assert_eq!(fs::read(root.join("renamed.txt")).unwrap(), b"delete me\n");
    });
}

#[test]
fn mark_locally_deleted_items_schedules_only_missing_targets() {
    use crate::svn_tools::{svn_workspace_action, Action};
    let f = Fixture::new();
    f.seed_directory();
    let root = f.root();
    fs::remove_file(root.join("delete.txt")).unwrap();
    fs::remove_file(root.join("text.txt")).unwrap();
    fs::write(root.join("text.txt"), "Restored before action").unwrap();
    fs::remove_file(root.join("folder/a.txt")).unwrap();
    fs::remove_file(root.join("folder/b.uasset")).unwrap();
    fs::remove_file(root.join("folder/hidden.txt")).unwrap();
    fs::remove_dir(root.join("folder")).unwrap();

    let branch = format!("{}/dev", f.url);
    runtime().block_on(async {
        let revision = w::remote(&f.dev, &branch).await.unwrap().0.revision;
        let mark = |target: &str| {
            svn_workspace_action(
                f.dev.clone(),
                branch.clone(),
                Action::MarkDeleted {
                    target: target.into(),
                },
            )
        };
        assert!(mark("text.txt").await.is_err());
        assert_eq!(
            fs::read(root.join("text.txt")).unwrap(),
            b"Restored before action"
        );
        for target in ["delete.txt", "folder"] {
            let patch = mark(target).await.unwrap().status.unwrap();
            assert_eq!(patch.subtrees, [target]);
            assert!(patch
                .entries
                .iter()
                .any(|entry| entry.path == target && entry.status_code == "deleted"));
            assert!(patch
                .entries
                .iter()
                .all(|entry| entry.status_code == "deleted"));
        }
        assert_eq!(
            w::remote(&f.dev, &branch).await.unwrap().0.revision,
            revision
        );
        let status = crate::svn::status(&f.dev).await.unwrap();
        assert!(status
            .iter()
            .any(|entry| entry.path == "folder/a.txt" && entry.status_code == "deleted"));
        assert!(status
            .iter()
            .any(|entry| entry.path == "text.txt" && entry.status_code == "modified"));
    });
}

#[test]
fn workspace_actions_refresh_only_affected_paths_and_keep_inherited_mime_rules() {
    use crate::svn_tools::{svn_workspace_action, Action};
    let f = Fixture::new();
    let branch = format!("{}/dev", f.url);
    let root = f.root();
    for directory in ["plain", "binary", "unrelated"] {
        fs::create_dir(root.join(directory)).unwrap();
        fs::write(root.join(directory).join("base.txt"), "original").unwrap();
        f.svn(Some(&f.dev), &["add", directory]);
    }
    f.svn(
        Some(&f.dev),
        &[
            "propset",
            "svn:auto-props",
            "*.modules = svn:mime-type=application/octet-stream",
            "binary",
        ],
    );
    f.svn(Some(&f.dev), &["commit", "-m", "add fixture directories"]);
    fs::write(root.join("unrelated/base.txt"), "keep local change").unwrap();
    fs::write(root.join("plain/manifest.modules@"), "纯中文内容没有英文").unwrap();
    fs::write(root.join("binary/manifest.modules"), "ASCII content").unwrap();

    runtime().block_on(async {
        crate::svn::capture_commands(&f.dev);
        let add = svn_workspace_action(
            f.dev.clone(),
            branch.clone(),
            Action::Add {
                target: "plain/manifest.modules@".into(),
            },
        )
        .await
        .unwrap();
        let commands = crate::svn::take_commands(&f.dev);
        let patch = add.status.unwrap();
        assert_eq!(patch.subtrees, ["plain/manifest.modules@"]);
        assert_eq!(patch.entries.len(), 1);
        assert_eq!(patch.entries[0].path, "plain/manifest.modules@");
        assert_eq!(patch.entries[0].status_code, "added");
        assert!(commands
            .iter()
            .filter(|args| args[0] == "status")
            .all(|args| args.last().unwrap() == "plain/manifest.modules@@"));
        assert!(
            commands.iter().any(|args| {
                args.starts_with(&["propget".into(), "svn:auto-props".into()])
                    && args.last().unwrap().ends_with("plain/manifest.modules@@")
                    && !args.iter().any(|arg| arg == "--recursive")
            }),
            "{commands:?}"
        );
        assert!(!f
            .svn(
                Some(&f.dev),
                &["proplist", "-v", "plain/manifest.modules@@"]
            )
            .contains("application/octet-stream"));

        svn_workspace_action(
            f.dev.clone(),
            branch.clone(),
            Action::Add {
                target: "binary/manifest.modules".into(),
            },
        )
        .await
        .unwrap();
        assert!(f
            .svn(Some(&f.dev), &["proplist", "-v", "binary/manifest.modules"])
            .contains("application/octet-stream"));
        assert_eq!(
            fs::read(root.join("unrelated/base.txt")).unwrap(),
            b"keep local change"
        );

        let moved = svn_workspace_action(
            f.dev.clone(),
            branch,
            Action::Move {
                target: "unrelated".into(),
                destination: "moved".into(),
            },
        )
        .await
        .unwrap()
        .status
        .unwrap();
        assert_eq!(moved.subtrees, ["unrelated", "moved"]);
        assert!(moved.entries.iter().any(|e| e.path == "moved" && e.history));
        assert!(moved
            .entries
            .iter()
            .any(|e| e.path == "unrelated/base.txt" && e.status_code == "deleted"));
        assert_eq!(
            fs::read(root.join("moved/base.txt")).unwrap(),
            b"keep local change"
        );
    });
}

#[test]
fn svn_tools_browser_transfer_and_patch_in_a_local_repository() {
    use crate::svn_tools::{run, Action};
    let f = Fixture::new();
    let url = format!("{}/dev", f.url);
    let root = f.root();
    let exported = f.temp.join("isolated-export");
    let import = f.temp.join("isolated-import");
    fs::create_dir(&import).unwrap();
    fs::write(import.join("artifact.txt"), "imported content\n").unwrap();
    runtime().block_on(async {
        let run = |action| run(&f.dev, &url, action);
        let entries = w::repository_list(f.dev.clone(), url.clone())
            .await
            .unwrap();
        assert!(entries
            .iter()
            .any(|entry| entry.name == "text.txt" && entry.kind == "file"));
        run(Action::Export {
            source: url.clone(),
            destination: exported.to_string_lossy().into_owned(),
            revision: None,
        })
        .await
        .unwrap();
        assert!(exported.join("text.txt").is_file());
        assert!(!exported.join(".svn").exists());
        assert!(run(Action::Export {
            source: ".".into(),
            destination: exported.to_string_lossy().into_owned(),
            revision: None,
        })
        .await
        .is_err());
        let folder = format!("{url}/Published%20files");
        run(Action::RemoteMkdir {
            destination: folder.clone(),
            message: "new remote directory".into(),
        })
        .await
        .unwrap();
        let child = format!("{folder}/Import");
        run(Action::Import {
            source: import.to_string_lossy().into_owned(),
            destination: child.clone(),
            message: "import test".into(),
        })
        .await
        .unwrap();
        let entries = w::repository_list(f.dev.clone(), child.clone())
            .await
            .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "artifact.txt");
        assert_eq!(
            f.svn(None, &["cat", &format!("{child}/artifact.txt")]),
            "imported content\n"
        );
        assert!(run(Action::RemoteMkdir {
            destination: "file:///unrelated/folder".into(),
            message: "no".into()
        })
        .await
        .is_err());
        fs::write(root.join("text.txt"), "patched content\n").unwrap();
        let patch = f.svn(Some(&f.dev), &["diff", "--", "text.txt"]);
        f.svn(Some(&f.dev), &["revert", "text.txt"]);
        let patch_path = f.temp.join("text.patch");
        fs::write(&patch_path, patch).unwrap();
        let patch_source = patch_path.to_string_lossy().into_owned();
        run(Action::Patch {
            source: patch_source.clone(),
            reverse: false,
        })
        .await
        .unwrap();
        assert_eq!(
            fs::read(root.join("text.txt")).unwrap(),
            b"patched content\n"
        );
        run(Action::Patch {
            source: patch_source,
            reverse: true,
        })
        .await
        .unwrap();
        assert_eq!(fs::read(root.join("text.txt")).unwrap(), b"base\n");
        assert!(run(Action::Mergeinfo {
            source: format!("{}/publish", f.url)
        })
        .await
        .is_ok());
    });
}

#[test]
fn svn_tools_branch_merge_uses_previewed_source_and_leaves_reviewable_changes() {
    let f = Fixture::new();
    let source = format!("{}/dev", f.url);
    let destination = format!("{}/publish", f.url);
    let working = Path::new(&f.publish);
    fs::write(f.root().join("text.txt"), "first approved source change\n").unwrap();
    f.svn(Some(&f.dev), &["commit", "-m", "first source revision"]);
    f.svn(Some(&f.publish), &["update"]);
    runtime().block_on(async {
        let plan = w::repository_branch_merge_preview(
            f.publish.clone(),
            source.clone(),
            destination.clone(),
        )
        .await
        .unwrap();
        assert_eq!(plan.kind, "branch-merge");
        assert_eq!(fs::read(working.join("text.txt")).unwrap(), b"base\n");
        fs::write(f.root().join("text.txt"), "another source revision\n").unwrap();
        f.svn(Some(&f.dev), &["commit", "-m", "later source revision"]);
        let outcome = w::execute_plan(&f.temp.join("merge-journal"), &plan.id)
            .await
            .unwrap();
        assert!(outcome.error.is_none(), "{outcome:?}");
        assert!(outcome.conflicts.is_empty());
        assert_eq!(
            fs::read(working.join("text.txt")).unwrap(),
            b"first approved source change\n"
        );
        assert_eq!(
            f.svn(None, &["cat", &format!("{destination}/text.txt")]),
            "base\n"
        );
        assert!(
            w::repository_branch_merge_preview(f.publish.clone(), source, destination)
                .await
                .is_err()
        );
    });
}

#[test]
fn automatic_binaries_resolution_keeps_bytes_and_skips_text_and_assets() {
    let f = Fixture::new();
    let binaries = [
        "Binaries/Win64/Build@.dll",
        "Plugins/Test/Binaries/Linux/lib.so",
        "Binaries/NoMime.bin",
        "Binaries/Property.bin",
        "Binaries/Tree.bin",
    ];
    let texts = ["Binaries/Notes.txt", "Binaries/Fake.dll"];
    for file in binaries.iter().chain(texts.iter()) {
        let full = f.root().join(file);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        if binaries.contains(file) {
            fs::write(full, [0, 1, 255]).unwrap();
        } else {
            fs::write(full, "base\n").unwrap();
        }
    }
    f.svn(
        Some(&f.dev),
        &["add", "--no-ignore", "--", "Binaries", "Plugins"],
    );
    f.svn(
        Some(&f.dev),
        &["propset", "test-property", "base", "Binaries/Property.bin"],
    );
    f.svn(
        Some(&f.dev),
        &["commit", "-m", "synthetic binary policy base"],
    );
    let observer = f
        .temp
        .join("binary-observer")
        .to_string_lossy()
        .into_owned();
    f.svn(None, &["checkout", &format!("{}/dev", f.url), &observer]);
    for file in binaries
        .iter()
        .chain(texts.iter())
        .chain(["asset.uasset"].iter())
    {
        if binaries.contains(file) || *file == "asset.uasset" {
            fs::write(f.root().join(file), [0, 7, 8]).unwrap();
            fs::write(Path::new(&observer).join(file), [0, 9, 10]).unwrap();
        } else {
            fs::write(f.root().join(file), "incoming\n").unwrap();
            fs::write(Path::new(&observer).join(file), "local\n").unwrap();
        }
    }
    f.svn(
        Some(&f.dev),
        &[
            "propset",
            "test-property",
            "incoming",
            "Binaries/Property.bin",
        ],
    );
    f.svn(
        Some(&observer),
        &["propset", "test-property", "local", "Binaries/Property.bin"],
    );
    f.svn(
        Some(&f.dev),
        &["delete", "--force", "--", "Binaries/Tree.bin"],
    );
    f.svn(
        Some(&f.dev),
        &["commit", "-m", "synthetic binary policy incoming"],
    );
    f.svn(Some(&observer), &["update", "--accept", "postpone"]);
    runtime().block_on(async {
        let data = f.temp.join("binary-policy-data");
        // Also handle a real binary whose MIME property is missing locally.
        f.svn(
            Some(&observer),
            &["propdel", "svn:mime-type", "Binaries/NoMime.bin"],
        );
        let url = format!("{}/dev", f.url);
        let conflicts = w::repository_conflicts(observer.clone()).await.unwrap();
        assert_eq!(conflicts.len(), 8, "{conflicts:?}");
        let before: Vec<_> = conflicts
            .iter()
            .map(|c| {
                (
                    c.path.clone(),
                    fs::read(Path::new(&observer).join(&c.path)).unwrap(),
                )
            })
            .collect();
        let files: Vec<_> = conflicts.iter().map(|conflict| conflict.path.clone()).collect();
        let working = Path::new(&observer).canonicalize().unwrap();
        let profile = f.temp.join("binary-profile");
        let legacy = working.join(".forksvn-conflicts");
        fs::write(&legacy, "local **/Binaries/**\n").unwrap();
        let no_rules = resolve_batch(&data, &profile, &observer, &files, &url).await.unwrap();
        assert!(no_rules.resolved.is_empty());
        assert!(no_rules.status.is_none());
        assert!(!data.exists());
        use crate::conflict_rules::{write_lists, RuleLists};
        write_lists(
            &profile,
            &working,
            &RuleLists {
                local: vec!["**/Binaries/**".into()],
                ..Default::default()
            },
        )
        .unwrap();
        fs::write(&legacy, "manual **\n").unwrap();
        crate::svn::capture_commands(&observer);
        let started = std::time::Instant::now();
        let result = resolve_batch(&data, &profile, &observer, &files, &url)
            .await
            .unwrap();
        assert!(result.failures.is_empty(), "{result:?}");
        assert!(!result.verification_failed);
        let resolved = result.resolved;
        assert_eq!(result.status.unwrap().paths, resolved);
        let commands = crate::svn::take_commands(&observer);
        let mut counts = std::collections::BTreeMap::new();
        for command in &commands {
            *counts.entry(command[0].as_str()).or_insert(0) += 1;
        }
        eprintln!(
            "AUTO_BINARY candidates={} resolved={} commands={} by_command={counts:?} elapsed_ms={:.1}",
            conflicts.len(),
            resolved.len(),
            commands.len(),
            started.elapsed().as_secs_f64() * 1000.
        );
        assert_eq!(counts.get("status"), Some(&2));
        assert_eq!(counts.get("resolve"), Some(&1));
        assert!(commands.len() <= 20, "{counts:?}");
        assert_eq!(resolved.len(), 3, "{resolved:?}");
        for file in &binaries[..3] {
            assert!(resolved.contains(&file.to_string()));
        }
        for (file, bytes) in before {
            assert_eq!(fs::read(Path::new(&observer).join(file)).unwrap(), bytes);
        }
        assert_eq!(
            f.svn(
                Some(&observer),
                &["propget", "test-property", "Binaries/Property.bin"]
            )
            .trim(),
            "local"
        );
        assert_eq!(
            w::repository_conflicts(observer.clone())
                .await
                .unwrap()
                .len(),
            5
        );
        write_lists(
            &profile,
            &working,
            &RuleLists {
                incoming: vec!["**/*.uasset".into(), "Binaries/**".into()],
                manual: vec!["Binaries/Tree.bin".into()],
                ..Default::default()
            },
        )
        .unwrap();
        let result = resolve_batch(&data, &profile, &observer, &files, &url)
            .await.unwrap();
        assert_eq!(result.resolved, ["asset.uasset"]);
        assert!(result.failures.is_empty(), "{result:?}");
        assert_eq!(fs::read(working.join("asset.uasset")).unwrap(), [0, 7, 8]);
        let remaining = w::repository_conflicts(observer.clone()).await.unwrap();
        assert!(remaining.iter().any(|item| item.path == "Binaries/Property.bin" && item.kind == "property"));
        assert!(remaining.iter().any(|item| item.path == "Binaries/Tree.bin" && item.kind == "tree"));
        assert!(resolve_batch(&data, &profile, &observer, &[binaries[0].into()], &url)
            .await.unwrap().status.is_none());
        assert!(resolve_batch(
            &data, &profile, &observer, &[binaries[0].into()], "file:///wrong/dev",
        ).await.is_err());
        let outside = resolve_batch(
            &data, &profile, &observer, &["../escape.dll".into()], &url,
        ).await.unwrap();
        assert!(outside.failures.contains_key("../escape.dll"));
        assert!(outside.status.is_none());
    });
}

#[test]
fn automatic_modules_resolution_restores_valid_local_manifests_and_keeps_working_edits() {
    let f = Fixture::new();
    let standard = "Binaries/Win64/UnrealEditor.modules";
    let edited = "Plugins/Test/Binaries/Win64/UnrealEditor.MODULES";
    let outside = "Content/Outside.modules";
    let notes = "Binaries/Notes.txt";
    let binary = "Binaries/Win64/Example.dll";
    let files = [standard, edited, outside, notes, binary];
    let manifest = |id: &str| {
        format!("{{\n  \"BuildId\": \"{id}\",\n  \"Modules\": {{\"Demo\": \"Demo.dll\"}}\n}}\n")
    };
    for file in files {
        let full = f.root().join(file);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        if file == binary {
            fs::write(full, [0, 1, 255]).unwrap();
        } else {
            fs::write(full, manifest("base")).unwrap();
        }
    }
    f.svn(
        Some(&f.dev),
        &["add", "--", "Binaries", "Plugins", "Content"],
    );
    f.svn(Some(&f.dev), &["commit", "-m", "synthetic modules base"]);
    let observer = f
        .temp
        .join("modules-observer")
        .to_string_lossy()
        .into_owned();
    let url = format!("{}/dev", f.url);
    f.svn(None, &["checkout", &url, &observer]);
    let local = manifest("local");
    let incoming = manifest("incoming");
    let merged = manifest("manually-reconciled");
    for file in files {
        let owner = Path::new(&observer).join(file);
        if file == binary {
            fs::write(f.root().join(file), [0, 7, 8]).unwrap();
            fs::write(owner, [0, 9, 10]).unwrap();
        } else {
            fs::write(f.root().join(file), &incoming).unwrap();
            fs::write(owner, &local).unwrap();
        }
    }
    f.svn(
        Some(&f.dev),
        &["commit", "-m", "synthetic incoming modules"],
    );
    f.svn(Some(&observer), &["update", "--accept", "postpone"]);
    let working = Path::new(&observer);
    let conflicted = fs::read_to_string(working.join(standard)).unwrap();
    assert!(conflicted.contains("<<<<<<<"));
    fs::write(working.join(edited), &merged).unwrap();

    runtime().block_on(async {
        let data = f.temp.join("modules-data");
        let profile = f.temp.join("modules-profile");
        use crate::conflict_rules::{write_lists, RuleLists};
        write_lists(
            &profile,
            &working.canonicalize().unwrap(),
            &RuleLists {
                local: vec!["**/Binaries/**".into()],
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!working.join(".forksvn-conflicts").exists());
        let files = files.map(String::from);
        crate::svn::capture_commands(&observer);
        let result = resolve_batch(&data, &profile, &observer, &files, &url)
            .await
            .unwrap();
        let commands = crate::svn::take_commands(&observer);
        assert!(result.failures.is_empty(), "{result:?}");
        assert!(!result.verification_failed);
        assert_eq!(result.resolved, [binary, standard, edited]);
        assert_eq!(result.status.unwrap().paths, result.resolved);
        let strategies: Vec<_> = commands
            .iter()
            .filter(|args| args[0] == "resolve")
            .map(|args| args[2].as_str())
            .collect();
        assert_eq!(strategies, ["working", "mine-full"]);
        assert_eq!(fs::read(working.join(binary)).unwrap(), [0, 9, 10]);
        assert_eq!(fs::read_to_string(working.join(standard)).unwrap(), local);
        assert_eq!(fs::read_to_string(working.join(edited)).unwrap(), merged);
        assert_eq!(
            w::repository_conflicts(observer.clone())
                .await
                .unwrap()
                .iter()
                .map(|conflict| conflict.path.as_str())
                .collect::<Vec<_>>(),
            [notes, outside],
        );
        let recovery: Vec<_> = fs::read_dir(data.join("recovery"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(recovery.len(), 3);
        let manifest_backup = recovery
            .into_iter()
            .find(|dir| {
                let text = fs::read_to_string(dir.join("manifest.json")).unwrap();
                let record: serde_json::Value = serde_json::from_str(&text).unwrap();
                record["path"] == standard && record["strategy"] == "mine-full"
            })
            .unwrap();
        assert_eq!(
            fs::read_to_string(manifest_backup.join("working-file")).unwrap(),
            conflicted
        );
    });
}

#[test]
fn automatic_incoming_resolution_uses_conflict_versions_and_preserves_unsafe_conflicts() {
    let f = Fixture::new();
    let binary = "Binaries/Editor.dll";
    let module = "Plugins/Test/Binaries/Editor.modules";
    let marked = "Binaries/Marked.modules";
    let property = "Binaries/Property.dll";
    let notes = "Binaries/Notes.txt";
    let tree = "Binaries/Deleted.dll";
    let files: [(&str, &[u8], &[u8], &[u8]); 6] = [
        (binary, &[0, 1], &[0, 2], &[0, 3]),
        (module, b"base\n", b"local\n", b"incoming\n"),
        (marked, b"base\n", b"local\n", b"<<<<<<< invalid\n"),
        (property, &[0, 1], &[0, 2], &[0, 3]),
        (notes, b"base\n", b"local\n", b"incoming\n"),
        (tree, &[0, 1], &[0, 2], &[0, 3]),
    ];
    for (file, base, _, _) in files {
        let path = f.root().join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, base).unwrap();
    }
    f.svn(Some(&f.dev), &["add", "Binaries", "Plugins"]);
    f.svn(
        Some(&f.dev),
        &["propset", "test-property", "base", property],
    );
    f.svn(Some(&f.dev), &["commit", "-m", "incoming policy base"]);
    let observer = f.temp.join("incoming-observer");
    let path = observer.to_str().unwrap();
    let url = format!("{}/dev", f.url);
    f.svn(None, &["checkout", &url, path]);

    for (file, _, local, incoming) in files {
        fs::write(observer.join(file), local).unwrap();
        fs::write(f.root().join(file), incoming).unwrap();
    }
    f.svn(
        Some(&f.dev),
        &["propset", "test-property", "incoming", property],
    );
    f.svn(Some(path), &["propset", "test-property", "local", property]);
    f.svn(Some(&f.dev), &["delete", "--force", "--", tree]);
    f.svn(Some(&f.dev), &["commit", "-m", "recorded incoming changes"]);
    f.svn(Some(path), &["update", "--accept", "postpone"]);
    fs::write(f.root().join(binary), [0, 4]).unwrap();
    f.svn(
        Some(&f.dev),
        &["commit", "-m", "newer than the conflict", binary],
    );

    runtime().block_on(async {
        let data = f.temp.join("incoming-policy-data");
        let profile = f.temp.join("incoming-profile");
        use crate::conflict_rules::{write_lists, RuleLists};
        write_lists(
            &profile,
            &observer.canonicalize().unwrap(),
            &RuleLists {
                incoming: vec!["**/Binaries/**".into()],
                ..Default::default()
            },
        )
        .unwrap();
        let candidates = files.map(|(file, _, _, _)| file.to_owned());
        let result = resolve_batch(&data, &profile, path, &candidates, &url)
            .await
            .unwrap();
        assert_eq!(result.resolved, [binary, module]);
        assert!(!result.verification_failed, "{result:?}");
        assert_eq!(result.failures.len(), 1, "{result:?}");
        assert!(result.failures[marked].contains("conflict markers"));
        assert_eq!(result.status.unwrap().paths, [binary, module]);
        assert_eq!(fs::read(observer.join(binary)).unwrap(), [0, 3]);
        assert_eq!(fs::read(observer.join(module)).unwrap(), b"incoming\n");
        let remaining: std::collections::BTreeSet<_> = w::repository_conflicts(path.into())
            .await
            .unwrap()
            .into_iter()
            .map(|conflict| conflict.path)
            .collect();
        assert_eq!(
            remaining,
            [marked, property, notes, tree].map(String::from).into()
        );
        let snapshots = fs::read_dir(data.join("recovery")).unwrap();
        let backup = snapshots
            .map(|snapshot| snapshot.unwrap().path())
            .find(|snapshot| {
                let record: serde_json::Value =
                    serde_json::from_slice(&fs::read(snapshot.join("manifest.json")).unwrap())
                        .unwrap();
                record["path"] == binary && record["strategy"] == "theirs-full"
            })
            .expect("the incoming strategy must back up the original bytes");
        assert_eq!(fs::read(backup.join("working-file")).unwrap(), [0, 2]);
    });
}

#[test]
fn automatic_binaries_resolution_maps_subworkspace_paths_and_respects_writer_lock() {
    let f = Fixture::new();
    fs::create_dir_all(f.root().join("Plugins/P/Binaries/Win64")).unwrap();
    let file = "Plugins/P/Binaries/Win64/Local.dll";
    fs::write(f.root().join(file), [0, 1, 2]).unwrap();
    f.svn(Some(&f.dev), &["add", "Plugins"]);
    f.svn(
        Some(&f.dev),
        &["commit", "-m", "synthetic subworkspace base"],
    );
    let observer = f
        .temp
        .join("binary-subworkspace")
        .to_string_lossy()
        .into_owned();
    f.svn(None, &["checkout", &format!("{}/dev", f.url), &observer]);
    fs::write(f.root().join(file), [0, 5, 6]).unwrap();
    fs::write(Path::new(&observer).join(file), [0, 8, 9]).unwrap();
    f.svn(
        Some(&f.dev),
        &["commit", "-m", "synthetic subworkspace incoming"],
    );
    f.svn(Some(&observer), &["update", "--accept", "postpone"]);
    runtime().block_on(async {
        let path = Path::new(&observer)
            .join("Plugins/P/Binaries")
            .to_string_lossy()
            .into_owned();
        let url = format!("{}/dev/Plugins/P/Binaries", f.url);
        let data = f.temp.join("binary-subworkspace-data");
        let profile = f.temp.join("subworkspace-profile");
        let working = Path::new(&path).canonicalize().unwrap();
        use crate::conflict_rules::{load, side, write_lists, RuleLists};
        write_lists(
            &profile,
            &working,
            &RuleLists {
                local: vec!["Win64/**".into()],
                ..Default::default()
            },
        )
        .unwrap();
        let parent = Path::new(&observer).canonicalize().unwrap();
        assert!(side(&load(&profile, &parent).unwrap(), "Win64/Local.dll").is_none());
        let guard = w::acquire(&observer).await.unwrap();
        let files = ["Win64/Local.dll".into()];
        assert!(resolve_batch(&data, &profile, &path, &files, &url)
            .await
            .is_err());
        drop(guard);
        let result = resolve_batch(&data, &profile, &path, &files, &url)
            .await
            .unwrap();
        assert!(result.failures.is_empty(), "{result:?}");
        let patch = result.status.unwrap();
        assert_eq!(patch.workspace, path);
        assert_eq!(patch.expected_url, url);
        assert_eq!(patch.paths, ["Win64/Local.dll"]);
        assert_eq!(
            fs::read(Path::new(&observer).join(file)).unwrap(),
            [0, 8, 9]
        );
    });
}

#[test]
fn history_presence_checks_mixed_versions_and_never_changes_working_files() {
    let f = Fixture::new();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let source = format!("{}/dev", f.url);
    let observer = f
        .temp
        .join("presence-observer")
        .to_string_lossy()
        .into_owned();
    f.svn(None, &["checkout", &source, &observer]);
    let base = f
        .svn(Some(&observer), &["info", "--show-item", "revision"])
        .trim()
        .to_string();
    fs::write(f.root().join("text.txt"), "new text\n").unwrap();
    fs::write(f.root().join("asset.uasset"), [0, 9, 8, 7]).unwrap();
    f.svn(Some(&f.dev), &["commit", "-m", "presence mixed fixture"]);
    let entries = runtime
        .block_on(crate::svn::log(
            &source,
            Some(1),
            None,
            None,
            None,
            None,
            None,
            None,
        ))
        .unwrap();
    let check = || {
        runtime
            .block_on(crate::svn::history_presence(
                &observer, &source, &source, &entries,
            ))
            .unwrap()
    };
    let status = f.svn(Some(&observer), &["status", "--xml"]);
    let original = fs::read(PathBuf::from(&observer).join("text.txt")).unwrap();
    assert_eq!(check().rows[0].state, "pending");
    assert_eq!(f.svn(Some(&observer), &["status", "--xml"]), status);
    assert_eq!(
        fs::read(PathBuf::from(&observer).join("text.txt")).unwrap(),
        original
    );
    f.svn(Some(&observer), &["update", "text.txt"]);
    assert_eq!(check().rows[0].state, "partial");
    f.svn(Some(&observer), &["update"]);
    assert_eq!(check().rows[0].state, "included");
    // An advanced root cannot hide a deliberately older child BASE revision.
    f.svn(Some(&observer), &["update", "-r", &base, "asset.uasset"]);
    assert_eq!(check().rows[0].state, "partial");
    f.svn(
        Some(&observer),
        &[
            "switch",
            &format!("{}/publish/asset.uasset", f.url),
            "asset.uasset",
        ],
    );
    assert_eq!(check().rows[0].state, "unknown");
    let other = runtime
        .block_on(crate::svn::history_presence(
            &observer,
            &source,
            &format!("{}/publish", f.url),
            &entries,
        ))
        .unwrap();
    assert!(!other.scope_matches);
    assert_eq!(other.rows[0].state, "unknown");
    assert!(runtime
        .block_on(crate::svn::history_presence(
            &observer,
            "file:///wrong/dev",
            &source,
            &entries
        ))
        .is_err());
}

#[test]
fn history_presence_keeps_missing_deleted_and_sparse_paths_unconfirmed() {
    let f = Fixture::new();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let source = format!("{}/dev", f.url);
    let observer = f
        .temp
        .join("presence-sparse")
        .to_string_lossy()
        .into_owned();
    f.svn(None, &["checkout", &source, &observer]);
    fs::write(f.root().join("new.txt"), "new\n").unwrap();
    fs::write(f.root().join("text.txt"), "changed\n").unwrap();
    f.svn(Some(&f.dev), &["add", "new.txt"]);
    f.svn(Some(&f.dev), &["commit", "-m", "presence additions"]);
    let entries = runtime
        .block_on(crate::svn::log(
            &source,
            Some(1),
            None,
            None,
            None,
            None,
            None,
            None,
        ))
        .unwrap();
    f.svn(Some(&observer), &["update", "text.txt"]);
    let result = runtime
        .block_on(crate::svn::history_presence(
            &observer, &source, &source, &entries,
        ))
        .unwrap();
    assert_eq!(result.rows[0].state, "unknown");
    assert_eq!(
        result.rows[0].included, 1,
        "one missing target cannot poison valid XML entries in its batch"
    );
    assert_eq!(result.rows[0].unknown, 1);
    f.svn(Some(&observer), &["update"]);
    assert_eq!(
        runtime
            .block_on(crate::svn::history_presence(
                &observer, &source, &source, &entries
            ))
            .unwrap()
            .rows[0]
            .state,
        "included"
    );
    f.svn(
        Some(&observer),
        &["update", "--set-depth", "exclude", "new.txt"],
    );
    assert_eq!(
        runtime
            .block_on(crate::svn::history_presence(
                &observer, &source, &source, &entries
            ))
            .unwrap()
            .rows[0]
            .state,
        "unknown"
    );
    f.svn(Some(&f.dev), &["delete", "delete.txt"]);
    f.svn(Some(&f.dev), &["commit", "-m", "presence deletion"]);
    let deleted = runtime
        .block_on(crate::svn::log(
            &source,
            Some(1),
            None,
            None,
            None,
            None,
            None,
            None,
        ))
        .unwrap();
    f.svn(Some(&observer), &["update"]);
    assert_eq!(
        runtime
            .block_on(crate::svn::history_presence(
                &observer, &source, &source, &deleted
            ))
            .unwrap()
            .rows[0]
            .state,
        "unknown"
    );
}

#[test]
fn history_presence_range_handles_deletions_directory_additions_and_edited_bytes() {
    let f = Fixture::new();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let source = format!("{}/dev", f.url);
    let observer = f.temp.join("range-observer").to_string_lossy().into_owned();
    f.svn(None, &["checkout", &source, &observer]);
    f.svn(Some(&f.dev), &["delete", "delete.txt"]);
    fs::create_dir_all(f.root().join("added-dir/empty")).unwrap();
    fs::write(f.root().join("added-dir/new.uasset"), [0, 255, 10]).unwrap();
    f.svn(Some(&f.dev), &["add", "added-dir"]);
    f.svn(
        Some(&f.dev),
        &["commit", "-m", "range delete and directory"],
    );
    let entries = runtime
        .block_on(crate::svn::log(
            &source,
            Some(1),
            None,
            None,
            None,
            None,
            None,
            None,
        ))
        .unwrap();
    let check = || {
        runtime
            .block_on(crate::svn::history_presence(
                &observer, &source, &source, &entries,
            ))
            .unwrap()
    };
    assert_eq!(check().rows[0].state, "pending");
    f.svn(Some(&observer), &["update"]);
    let result = check();
    assert_eq!(result.rows[0].state, "included");
    assert_eq!(result.rows[0].basis, "range");
    assert!(result.rows[0].reasons.is_empty());
    // Harmless edits change disk bytes, not the BASE ancestry. No check may revert them.
    let file = PathBuf::from(&observer).join("text.txt");
    fs::write(&file, "uncommitted working bytes").unwrap();
    let status = f.svn(Some(&observer), &["status"]);
    assert_eq!(check().rows[0].state, "included");
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "uncommitted working bytes"
    );
    assert_eq!(f.svn(Some(&observer), &["status"]), status);
    // A schedule change changes wc.db and must invalidate the cached complete range.
    f.svn(Some(&observer), &["delete", "added-dir"]);
    let scheduled = check();
    assert_eq!(scheduled.rows[0].state, "unknown");
    assert!(scheduled.rows[0].reasons.contains(&"scheduled"));
}

#[test]
fn history_presence_finishes_large_mixed_revision_commits_without_truncating_paths() {
    let f = Fixture::new();
    f.seed_directory();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let source = format!("{}/dev", f.url);
    let observer = f.temp.join("large-presence").to_string_lossy().into_owned();
    f.svn(None, &["checkout", &source, &observer]);
    for index in 0..2055 {
        fs::write(
            f.root().join(format!("folder/presence-{index}.txt")),
            "synthetic",
        )
        .unwrap();
    }
    f.svn(Some(&f.dev), &["add", "--force", "folder"]);
    f.svn(Some(&f.dev), &["commit", "-m", "large synthetic presence"]);
    let entries = runtime
        .block_on(crate::svn::log(
            &source,
            Some(1),
            None,
            None,
            None,
            None,
            None,
            None,
        ))
        .unwrap();
    f.svn(Some(&observer), &["update", "folder"]);
    let result = runtime
        .block_on(crate::svn::history_presence(
            &observer, &source, &source, &entries,
        ))
        .unwrap();
    assert_eq!(result.rows[0].state, "included");
    assert_eq!(result.rows[0].included, 2055);
    assert_eq!(result.rows[0].unknown, 0);
}

#[test]
fn internal_revision_comparison_and_properties_are_read_only() {
    use crate::svn_tools::{workspace_compare, ComparisonTarget};

    let fixture = Fixture::new();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let before = fixture
        .svn(Some(&fixture.dev), &["info", "--show-item", "revision"])
        .trim()
        .parse::<u64>()
        .unwrap();
    fs::write(fixture.root().join("text.txt"), "committed version\n").unwrap();
    fixture.svn(Some(&fixture.dev), &["commit", "-m", "comparison fixture"]);
    fixture.svn(Some(&fixture.dev), &["update", "--", "text.txt"]);
    assert_eq!(
        fixture
            .svn(Some(&fixture.dev), &["info", "--show-item", "revision"])
            .trim(),
        before.to_string()
    );
    let after = fixture
        .svn(
            Some(&fixture.dev),
            &["info", "--show-item", "revision", "text.txt"],
        )
        .trim()
        .parse::<u64>()
        .unwrap();
    fs::write(fixture.root().join("text.txt"), "uncommitted version\n").unwrap();
    fs::write(fixture.root().join("asset.uasset"), [0, 255, 2, 9]).unwrap();
    fixture.svn(Some(&fixture.dev), &["propset", "svn:ignore", "*.tmp", "."]);
    fixture.svn(
        Some(&fixture.dev),
        &["propset", "test:local", "working property", "text.txt"],
    );
    let status = fixture.svn(Some(&fixture.dev), &["status"]);
    let source = format!("{}/dev", fixture.url);
    let compare = |old, new, target| {
        runtime
            .block_on(workspace_compare(
                fixture.dev.clone(),
                source.clone(),
                old,
                new,
                target,
            ))
            .unwrap()
    };
    let comparison = compare(before, Some(after), ComparisonTarget::Revision);
    assert!(comparison.contains("+committed version"));
    assert!(!comparison.contains("uncommitted version"));
    let base = compare(before, None, ComparisonTarget::Base);
    assert!(base.contains("+committed version"));
    assert!(!base.contains("uncommitted version") && !base.contains("test:local"));
    let working = compare(after, None, ComparisonTarget::Working);
    assert!(working.contains("+uncommitted version"));
    let properties = runtime
        .block_on(crate::svn_tools::workspace_properties(
            fixture.dev.clone(),
            "text.txt".into(),
        ))
        .unwrap();
    assert!(properties.contains("test:local"));
    assert!(!properties.contains("svn:ignore"));
    assert!(!properties.contains("uncommitted version"));
    assert_eq!(fixture.svn(Some(&fixture.dev), &["status"]), status);
}
fn isolated_test_parent(parent: &Path) -> bool {
    !parent
        .ancestors()
        .any(|ancestor| ancestor.join(".svn").exists() || ancestor.join(".git").exists())
}

#[test]
fn temporary_roots_reject_existing_version_control_workspaces() {
    let parent = std::env::temp_dir();
    assert!(isolated_test_parent(&parent));
    let root = parent.join(format!("orcasvn-temp-boundary-{}", w::id()));
    fs::create_dir(&root).unwrap();
    let nested = root.join("nested").join("temporary");
    assert!(isolated_test_parent(&nested));
    for marker in [".svn", ".git"] {
        fs::create_dir(root.join(marker)).unwrap();
        assert!(!isolated_test_parent(&root));
        assert!(!isolated_test_parent(&nested));
        fs::remove_dir(root.join(marker)).unwrap();
    }
    fs::write(root.join(".git"), "gitdir: ../metadata").unwrap();
    assert!(!isolated_test_parent(&nested));
    fs::remove_file(root.join(".git")).unwrap();
    assert!(isolated_test_parent(&nested));
    fs::remove_dir(&root).unwrap();
}

impl Fixture {
    pub(crate) fn new() -> Self {
        let parent = std::env::temp_dir();
        assert!(
            isolated_test_parent(&parent),
            "Test temporary directories must be outside existing working copies"
        );
        fs::create_dir_all(&parent).unwrap();
        let parent = PathBuf::from(crate::strip_verbatim_prefix(
            &fs::canonicalize(parent).unwrap().to_string_lossy(),
        ));
        assert!(
            isolated_test_parent(&parent),
            "Resolved test temporary directories must be outside existing working copies"
        );
        let temp = parent.join(format!("orcasvn-workflow-{}", w::id()));
        fs::create_dir(&temp).unwrap();
        let repo = temp.join("repository");
        let output = Command::new("svnadmin")
            .arg("create")
            .arg(&repo)
            .output()
            .expect("svnadmin is required for workflow integration tests");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let url = url::Url::from_directory_path(&repo)
            .unwrap()
            .to_string()
            .trim_end_matches('/')
            .to_string();
        let fixture = Self {
            dev: temp.join("dev").to_string_lossy().into_owned(),
            publish: temp.join("publish").to_string_lossy().into_owned(),
            temp,
            url,
        };
        fixture.svn(
            None,
            &["mkdir", &format!("{}/dev", fixture.url), "-m", "dev"],
        );
        fixture.svn(
            None,
            &["checkout", &format!("{}/dev", fixture.url), &fixture.dev],
        );
        fs::write(PathBuf::from(&fixture.dev).join("text.txt"), "base\n").unwrap();
        fs::write(
            PathBuf::from(&fixture.dev).join("asset.uasset"),
            [0, 1, 255, 7],
        )
        .unwrap();
        fs::write(
            PathBuf::from(&fixture.dev).join("delete.txt"),
            "delete me\n",
        )
        .unwrap();
        fixture.svn(
            Some(&fixture.dev),
            &["add", "text.txt", "asset.uasset", "delete.txt"],
        );
        fixture.svn(Some(&fixture.dev), &["commit", "-m", "initial"]);
        fixture.svn(
            None,
            &[
                "copy",
                &format!("{}/dev", fixture.url),
                &format!("{}/publish", fixture.url),
                "-m",
                "publish",
            ],
        );
        fixture.svn(
            None,
            &[
                "checkout",
                &format!("{}/publish", fixture.url),
                &fixture.publish,
            ],
        );
        fixture.svn(Some(&fixture.dev), &["update"]);
        fixture
    }
    pub(crate) fn svn(&self, cwd: Option<&str>, args: &[&str]) -> String {
        let mut command = Command::new("svn");
        command.arg("--non-interactive").args(args);
        if let Some(path) = cwd {
            command.current_dir(path);
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{args:?}\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }
    pub(crate) fn root(&self) -> PathBuf {
        PathBuf::from(&self.dev)
    }
    fn seed_directory(&self) {
        fs::create_dir(self.root().join("folder")).unwrap();
        fs::write(self.root().join("folder/a.txt"), "original-a").unwrap();
        fs::write(self.root().join("folder/b.uasset"), [0, 8, 255]).unwrap();
        fs::write(self.root().join("folder/hidden.txt"), "original-hidden").unwrap();
        self.svn(Some(&self.dev), &["add", "--", "folder"]);
        self.svn(Some(&self.dev), &["commit", "-m", "synthetic directory"]);
        self.svn(Some(&self.dev), &["update"]);
    }
}

#[test]
fn external_merge_inputs_preserve_conflict_versions_and_require_separate_resolution() {
    let fixture = Fixture::new();
    fs::write(
        PathBuf::from(&fixture.publish).join("text.txt"),
        "incoming version\n",
    )
    .unwrap();
    fixture.svn(
        Some(&fixture.publish),
        &["commit", "-m", "incoming fixture"],
    );
    fs::write(fixture.root().join("text.txt"), "local version\n").unwrap();
    fixture.svn(
        Some(&fixture.dev),
        &[
            "switch",
            "--accept",
            "postpone",
            "--",
            &format!("{}/publish", fixture.url),
            ".",
        ],
    );
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let before = runtime
        .block_on(w::repository_conflicts(fixture.dev.clone()))
        .unwrap();
    assert_eq!(before.len(), 1);
    let directory = fixture.temp.join("merge-inputs");
    fs::create_dir(&directory).unwrap();
    let inputs = runtime
        .block_on(crate::external_tools::prepare_merge_inputs(
            &fixture.dev,
            "text.txt",
            &directory,
        ))
        .unwrap();
    assert_eq!(fs::read_to_string(&inputs["base"]).unwrap(), "base\n");
    assert_eq!(
        fs::read_to_string(&inputs["mine"]).unwrap(),
        "local version\n"
    );
    assert_eq!(
        fs::read_to_string(&inputs["theirs"]).unwrap(),
        "incoming version\n"
    );
    fs::write(&inputs["merged"], "manually merged\n").unwrap();
    assert_eq!(
        fs::read_to_string(fixture.root().join("text.txt")).unwrap(),
        "manually merged\n"
    );
    assert_eq!(
        runtime
            .block_on(w::repository_conflicts(fixture.dev.clone()))
            .unwrap()
            .len(),
        1
    );
    for version in &before[0].versions {
        if version.side != "working" {
            assert_eq!(
                fs::read_to_string(fixture.root().join(&version.path)).unwrap(),
                match version.side.as_str() {
                    "base" => "base\n",
                    "local" => "local version\n",
                    _ => "incoming version\n",
                }
            );
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        if self.temp.parent().and_then(|p| fs::canonicalize(p).ok())
            == fs::canonicalize(std::env::temp_dir()).ok()
            && self
                .temp
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("orcasvn-workflow-")
        {
            let _ = fs::remove_dir_all(&self.temp);
        }
    }
}
pub(crate) fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

#[test]
fn browse_switch_and_cherry_pick_real_repository() {
    let f = Fixture::new();
    let rt = runtime();
    rt.block_on(async {
        let entries = w::repository_list(f.publish.clone(), f.url.clone())
            .await
            .unwrap();
        assert_eq!(entries.len(), 2);
        let branch = w::repository_branch(f.publish.clone(), format!("{}/dev", f.url))
            .await
            .unwrap();
        assert_eq!(branch.url, format!("{}/dev", f.url));
        assert_eq!(branch.kind, "dir");
        fs::write(f.root().join("text.txt"), "picked\n").unwrap();
        f.svn(Some(&f.dev), &["commit", "-m", "pick this"]);
        let history = crate::svn::log(
            &format!("{}/dev", f.url),
            Some(10),
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(history[0].revision, 4);
        assert!(history[0].message.contains("pick this"));
        f.svn(Some(&f.publish), &["update"]);
        let preview = w::repository_preview(f.publish.clone(), format!("{}/dev", f.url), Some(4))
            .await
            .unwrap();
        assert_eq!(
            fs::read_to_string(PathBuf::from(&f.publish).join("text.txt")).unwrap(),
            "base\n"
        );
        let result = w::execute_plan(&f.temp.join("data"), &preview.id)
            .await
            .unwrap();
        assert!(result.error.is_none(), "{result:?}");
        assert!(result.conflicts.is_empty());
        assert_eq!(
            fs::read_to_string(PathBuf::from(&f.publish).join("text.txt")).unwrap(),
            "picked\n"
        );
        assert!(f.svn(Some(&f.publish), &["status"]).contains("text.txt"));
        f.svn(Some(&f.publish), &["commit", "-m", "merge r4"]);
        f.svn(Some(&f.publish), &["update"]);
        assert!(
            w::repository_preview(f.publish.clone(), format!("{}/dev", f.url), Some(4))
                .await
                .is_err()
        );
        let plan = w::repository_preview(f.publish.clone(), format!("{}/dev", f.url), None)
            .await
            .unwrap();
        let result = w::execute_plan(&f.temp.join("data"), &plan.id)
            .await
            .unwrap();
        assert!(result.error.is_none(), "{result:?}");
        assert!(result.identity.unwrap().url.ends_with("/dev"));
    });
}
#[test]
fn dirty_and_changed_previews_are_rejected_and_writers_exclude_each_other() {
    let f = Fixture::new();
    runtime().block_on(async {
        let plan = w::repository_preview(f.publish.clone(), format!("{}/dev", f.url), None)
            .await
            .unwrap();
        fs::write(PathBuf::from(&f.publish).join("text.txt"), "unsaved\n").unwrap();
        assert!(w::execute_plan(&f.temp.join("data"), &plan.id)
            .await
            .is_err());
        let _writer = w::acquire(&f.dev).await.unwrap();
        assert!(w::acquire(&f.dev).await.is_err());
        assert_eq!(
            fs::read_to_string(PathBuf::from(&f.publish).join("text.txt")).unwrap(),
            "unsaved\n"
        );
    });
}

#[test]
fn switch_preserves_local_content_properties_schedules_and_untracked_directories() {
    let f = Fixture::new();
    runtime().block_on(async {
        let root = f.root();
        fs::write(root.join("asset.uasset"), [0, 42, 255, 3]).unwrap();
        f.svn(
            Some(&f.dev),
            &["propset", "custom", "local-value", "asset.uasset"],
        );
        fs::write(root.join("added.txt"), "local addition").unwrap();
        f.svn(Some(&f.dev), &["add", "added.txt"]);
        f.svn(Some(&f.dev), &["delete", "delete.txt"]);
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::write(
            root.join(".git/synthetic-marker"),
            "leave nested repository alone",
        )
        .unwrap();
        fs::create_dir_all(root.join("untracked/sub")).unwrap();
        fs::write(root.join("untracked/sub/keep.bin"), [0, 7, 255]).unwrap();
        fs::write(
            PathBuf::from(&f.publish).join("text.txt"),
            "target branch\n",
        )
        .unwrap();
        f.svn(Some(&f.publish), &["commit", "-m", "target change"]);
        let plan = w::repository_preview(f.dev.clone(), format!("{}/publish", f.url), None)
            .await
            .unwrap();
        assert!(plan.local_changes.contains(&"asset.uasset".into()));
        assert!(plan.local_changes.contains(&"added.txt".into()));
        let result = w::execute_plan(&f.temp.join("data"), &plan.id)
            .await
            .unwrap();
        assert!(result.error.is_none(), "{result:?}");
        assert!(result.conflicts.is_empty());
        assert_eq!(
            fs::read(root.join("asset.uasset")).unwrap(),
            [0, 42, 255, 3]
        );
        assert!(f
            .svn(Some(&f.dev), &["propget", "custom", "asset.uasset"])
            .contains("local-value"));
        assert_eq!(
            fs::read_to_string(root.join("text.txt")).unwrap(),
            "target branch\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("added.txt")).unwrap(),
            "local addition"
        );
        assert!(!root.join("delete.txt").exists());
        assert_eq!(
            fs::read(root.join("untracked/sub/keep.bin")).unwrap(),
            [0, 7, 255]
        );
        assert_eq!(
            fs::read_to_string(root.join(".git/synthetic-marker")).unwrap(),
            "leave nested repository alone"
        );
        let status = w::local_status(&f.dev, false).await.unwrap();
        assert!(status
            .iter()
            .any(|s| s.path == "added.txt" && s.status_code == "added"));
        assert!(status
            .iter()
            .any(|s| s.path == "delete.txt" && s.status_code == "deleted"));
        assert!(!f.temp.join("data/recovery").exists());
        let journal: serde_json::Value = serde_json::from_slice(
            &fs::read(f.temp.join(format!("data/operations/{}.json", plan.id))).unwrap(),
        )
        .unwrap();
        assert!(journal["after"].is_null());
    });
}

#[test]
fn switch_merges_non_overlapping_edits_in_the_same_file() {
    let f = Fixture::new();
    runtime().block_on(async {
        let base = (0..12).map(|i| format!("line {i}\n")).collect::<String>();
        fs::write(f.root().join("shared.txt"), &base).unwrap();
        f.svn(Some(&f.dev), &["add", "shared.txt"]);
        f.svn(Some(&f.dev), &["commit", "-m", "shared base"]);
        let target_url = format!("{}/switch-target", f.url);
        f.svn(
            None,
            &[
                "copy",
                &format!("{}/dev", f.url),
                &target_url,
                "-m",
                "related branch",
            ],
        );
        let target = f.temp.join("target").to_string_lossy().into_owned();
        f.svn(None, &["checkout", &target_url, &target]);
        fs::write(
            PathBuf::from(&target).join("shared.txt"),
            base.replace("line 11\n", "incoming last line\n"),
        )
        .unwrap();
        f.svn(Some(&target), &["commit", "-m", "incoming end edit"]);
        fs::write(
            f.root().join("shared.txt"),
            base.replace("line 0\n", "local first line\n"),
        )
        .unwrap();
        let plan = w::repository_preview(f.dev.clone(), target_url, None)
            .await
            .unwrap();
        let result = w::execute_plan(&f.temp.join("data"), &plan.id)
            .await
            .unwrap();
        assert!(result.error.is_none(), "{result:?}");
        assert!(result.conflicts.is_empty());
        let merged = fs::read_to_string(f.root().join("shared.txt")).unwrap();
        assert!(merged.starts_with("local first line\n"));
        assert!(merged.ends_with("incoming last line\n"));
    });
}

#[test]
fn switch_defers_text_and_binary_conflicts_without_selecting_a_winner() {
    let f = Fixture::new();
    runtime().block_on(async {
        fs::write(f.root().join("text.txt"), "local text\n").unwrap();
        fs::write(f.root().join("asset.uasset"), [0, 42, 255, 3]).unwrap();
        fs::write(
            PathBuf::from(&f.publish).join("text.txt"),
            "incoming text\n",
        )
        .unwrap();
        fs::write(
            PathBuf::from(&f.publish).join("asset.uasset"),
            [0, 64, 254, 6],
        )
        .unwrap();
        f.svn(
            Some(&f.publish),
            &["commit", "-m", "conflicting target changes"],
        );
        let plan = w::repository_preview(f.dev.clone(), format!("{}/publish", f.url), None)
            .await
            .unwrap();
        let result = w::execute_plan(&f.temp.join("data"), &plan.id)
            .await
            .unwrap();
        assert!(result.conflicts.contains(&"text.txt".into()), "{result:?}");
        assert!(
            result.conflicts.contains(&"asset.uasset".into()),
            "{result:?}"
        );
        assert_eq!(
            fs::read(f.root().join("asset.uasset")).unwrap(),
            [0, 42, 255, 3]
        );
        let text = fs::read_to_string(f.root().join("text.txt")).unwrap();
        assert!(text.contains("local text"));
        assert!(text.contains("incoming text"));
        let conflicts = w::repository_conflicts(f.dev.clone()).await.unwrap();
        assert_eq!(conflicts.len(), 2);
        assert!(conflicts.iter().all(|c| !c.versions.is_empty()));
        assert!(!f.temp.join("data/recovery").exists());
    });
}

#[test]
fn switch_rejects_changes_to_already_modified_bytes_or_properties_after_preview() {
    let f = Fixture::new();
    runtime().block_on(async {
        fs::write(f.root().join("text.txt"), "local1\n").unwrap();
        let plan = w::repository_preview(f.dev.clone(), format!("{}/publish", f.url), None)
            .await
            .unwrap();
        fs::write(f.root().join("text.txt"), "local2\n").unwrap();
        assert!(w::execute_plan(&f.temp.join("data"), &plan.id)
            .await
            .is_err());
        assert_eq!(
            w::identity(&f.dev).await.unwrap().url,
            format!("{}/dev", f.url)
        );
        f.svn(Some(&f.dev), &["propset", "custom", "first", "text.txt"]);
        let plan = w::repository_preview(f.dev.clone(), format!("{}/publish", f.url), None)
            .await
            .unwrap();
        f.svn(Some(&f.dev), &["propset", "custom", "later", "text.txt"]);
        assert!(w::execute_plan(&f.temp.join("data"), &plan.id)
            .await
            .is_err());
        assert_eq!(
            fs::read_to_string(f.root().join("text.txt")).unwrap(),
            "local2\n"
        );
    });
}

#[test]
fn switch_reports_untracked_obstructions_without_overwriting_the_local_file() {
    let f = Fixture::new();
    runtime().block_on(async {
        fs::write(f.root().join("new.txt"), "local unversioned").unwrap();
        fs::write(
            PathBuf::from(&f.publish).join("new.txt"),
            "incoming versioned",
        )
        .unwrap();
        f.svn(Some(&f.publish), &["add", "new.txt"]);
        f.svn(Some(&f.publish), &["commit", "-m", "add colliding target"]);
        let plan = w::repository_preview(f.dev.clone(), format!("{}/publish", f.url), None)
            .await
            .unwrap();
        let result = w::execute_plan(&f.temp.join("data"), &plan.id)
            .await
            .unwrap();
        assert!(
            result.error.is_some() || !result.conflicts.is_empty(),
            "{result:?}"
        );
        assert_eq!(
            fs::read_to_string(f.root().join("new.txt")).unwrap(),
            "local unversioned"
        );
    });
}

#[test]
fn switch_policy_does_not_relax_the_clean_tree_requirement_for_cherry_pick() {
    let f = Fixture::new();
    runtime().block_on(async {
        fs::write(f.root().join("text.txt"), "local\n").unwrap();
        let error = w::repository_preview(f.dev.clone(), format!("{}/publish", f.url), Some(2))
            .await
            .unwrap_err();
        assert!(error.contains("Commit, stash or resolve"));
        assert_eq!(
            fs::read_to_string(f.root().join("text.txt")).unwrap(),
            "local\n"
        );
    });
}
#[test]
fn stash_preview_batches_metadata_and_deduplicates_overlapping_selections() {
    let f = Fixture::new();
    let root = f.root();
    let dir = root.join("stash-batch");
    fs::create_dir(&dir).unwrap();
    let files: Vec<_> = (0..48)
        .map(|index| format!("stash-batch/asset @ {index}.txt"))
        .collect();
    for file in &files {
        fs::write(root.join(file), "pristine contents").unwrap();
    }
    f.svn(Some(&f.dev), &["add", "stash-batch"]);
    f.svn(Some(&f.dev), &["commit", "-m", "seed scoped stash paths"]);
    for file in &files {
        fs::write(root.join(file), "preserve the local bytes").unwrap();
    }
    let mut selected = files.clone();
    selected.push("stash-batch".into());
    crate::svn::capture_commands(&f.dev);
    let rows = runtime()
        .block_on(stash::asset_stash_candidates(f.dev.clone(), selected))
        .unwrap();
    let commands = crate::svn::take_commands(&f.dev);
    assert_eq!(rows.len(), files.len());
    assert!(rows
        .iter()
        .all(|row| row.status == "modified" && !row.directory));
    assert_eq!(
        commands.iter().filter(|args| args[0] == "status").count(),
        2
    );
    // Root identity and one info batch. Parent ownership is checked with scoped status.
    assert_eq!(
        commands.iter().filter(|args| args[0] == "info").count(),
        2,
        "{commands:?}"
    );
    assert!(commands
        .iter()
        .any(|args| args[0] == "info" && args.len() == 3 + files.len()));
    assert_eq!(
        fs::read(root.join(&files[0])).unwrap(),
        b"preserve the local bytes"
    );

    let new_files: Vec<_> = (0..48)
        .map(|index| format!("stash-batch/new asset @ {index}.txt"))
        .collect();
    for file in &new_files {
        fs::write(root.join(file), "new local asset").unwrap();
    }
    crate::svn::capture_commands(&f.dev);
    let rows = runtime()
        .block_on(stash::asset_stash_candidates(f.dev.clone(), new_files))
        .unwrap();
    let commands = crate::svn::take_commands(&f.dev);
    assert_eq!(rows.len(), 48);
    assert!(rows.iter().all(|row| row.status == "unversioned"));
    assert_eq!(
        commands
            .iter()
            .map(|args| args[0].as_str())
            .collect::<Vec<_>>(),
        ["info", "status", "status"],
        "one ownership check for the shared parent"
    );
}

#[test]
fn binary_stash_round_trip_preserves_large_files_properties_and_schedules() {
    let f = Fixture::new();
    let root = f.root();
    let data = f.temp.join("data");
    let binary = vec![137u8; 3 * 1024 * 1024 + 17];
    fs::write(root.join("asset.uasset"), &binary).unwrap();
    fs::write(root.join("新资产@.umap"), &binary).unwrap();
    fs::write(root.join("added.txt"), "new\r\n").unwrap();
    fs::create_dir(root.join("empty")).unwrap();
    f.svn(Some(&f.dev), &["add", "added.txt"]);
    f.svn(Some(&f.dev), &["delete", "delete.txt"]);
    fs::write(f.temp.join("property-value"), "中文值".as_bytes()).unwrap();
    f.svn(
        Some(&f.dev),
        &[
            "propset",
            "custom",
            "--file",
            &f.temp.join("property-value").to_string_lossy(),
            "asset.uasset",
        ],
    );
    runtime().block_on(async {
        let info = w::identity(&f.dev).await.unwrap();
        let files: Vec<_> = [
            "asset.uasset",
            "新资产@.umap",
            "added.txt",
            "delete.txt",
            "empty",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        let record = stash::create(&data, &f.dev, "UE WIP", &files, &info.url)
            .await
            .unwrap();
        assert_eq!(record.phase, "complete", "{record:?}");
        assert_eq!(fs::read(root.join("asset.uasset")).unwrap(), [0, 1, 255, 7]);
        assert!(!root.join("新资产@.umap").exists());
        assert!(root.join("delete.txt").exists());
        let result = stash::apply(&data, &f.dev, &record.id, true, &[])
            .await
            .unwrap();
        assert_eq!(result.phase, "popped", "{result:?}");
        assert_eq!(fs::read(root.join("asset.uasset")).unwrap(), binary);
        assert_eq!(fs::read(root.join("新资产@.umap")).unwrap(), binary);
        assert!(!root.join("delete.txt").exists());
        assert!(root.join("empty").is_dir());
        let status = f.svn(Some(&f.dev), &["status"]);
        assert!(status
            .lines()
            .any(|l| l.starts_with('A') && l.contains("added.txt")));
        assert!(status
            .lines()
            .any(|l| l.starts_with('D') && l.contains("delete.txt")));
        let prop = f.svn(
            Some(&f.dev),
            &["propget", "--xml", "custom", "asset.uasset"],
        );
        assert!(prop.contains("中文值"), "{prop}\n{record:?}");
    });
}
#[test]
fn stash_refuses_changed_targets_wrong_branch_and_traversal() {
    let f = Fixture::new();
    let data = f.temp.join("data");
    fs::write(f.root().join("asset.uasset"), [0, 10, 20]).unwrap();
    runtime().block_on(async {
        let info = w::identity(&f.dev).await.unwrap();
        let record = stash::create(&data, &f.dev, "work", &["asset.uasset".into()], &info.url)
            .await
            .unwrap();
        fs::write(f.root().join("asset.uasset"), [0, 99]).unwrap();
        assert!(stash::apply(&data, &f.dev, &record.id, true, &[])
            .await
            .is_err());
        assert_eq!(fs::read(f.root().join("asset.uasset")).unwrap(), [0, 99]);
        assert!(stash::apply(&data, &f.publish, &record.id, true, &[])
            .await
            .is_err());
        assert!(w::safe_child(&f.root(), "../outside").is_err());
        assert!(w::safe_child(&f.root(), ".SVN/wc.db").is_err());
        assert_eq!(stash::read(&data, &record.id).unwrap().phase, "complete");
    });
}

#[test]
fn cherry_pick_conflict_is_detected_and_resolved_with_a_backup() {
    let f = Fixture::new();
    runtime().block_on(async {
        fs::write(f.root().join("text.txt"), "dev version\n").unwrap();
        f.svn(Some(&f.dev), &["commit", "-m", "dev"]);
        fs::write(
            PathBuf::from(&f.publish).join("text.txt"),
            "publish version\n",
        )
        .unwrap();
        f.svn(Some(&f.publish), &["commit", "-m", "publish"]);
        f.svn(Some(&f.publish), &["update"]);
        let preview = w::repository_preview(f.publish.clone(), format!("{}/dev", f.url), Some(4))
            .await
            .unwrap();
        let result = w::execute_plan(&f.temp.join("data"), &preview.id)
            .await
            .unwrap();
        assert!(result.error.is_none());
        assert_eq!(result.conflicts, ["text.txt"]);
        let conflicts = w::repository_conflicts(f.publish.clone()).await.unwrap();
        assert_eq!(conflicts[0].kind, "content");
        assert!(!conflicts[0].versions.is_empty(), "{conflicts:?}");
        let result = w::resolve(
            &f.temp.join("data"),
            &f.publish,
            "text.txt",
            "mine-full",
            &format!("{}/publish", f.url),
        )
        .await
        .unwrap();
        assert!(result.error.is_none(), "{result:?}");
        assert!(result.conflicts.is_empty());
        assert_eq!(
            fs::read_to_string(PathBuf::from(&f.publish).join("text.txt")).unwrap(),
            "publish version\n"
        );
        assert!(f.temp.join("data/recovery").is_dir());
    });
}
#[test]
fn undo_refuses_unrelated_edits_and_reverts_only_an_unchanged_application() {
    let f = Fixture::new();
    let data = f.temp.join("data");
    runtime().block_on(async {
        fs::write(f.root().join("text.txt"), "picked\n").unwrap();
        fs::write(f.root().join("new.txt"), "new\n").unwrap();
        f.svn(Some(&f.dev), &["add", "new.txt"]);
        f.svn(Some(&f.dev), &["commit", "-m", "dev"]);
        f.svn(Some(&f.publish), &["update"]);
        let preview = w::repository_preview(f.publish.clone(), format!("{}/dev", f.url), Some(4))
            .await
            .unwrap();
        w::execute_plan(&data, &preview.id).await.unwrap();
        let asset = PathBuf::from(&f.publish).join("asset.uasset");
        fs::write(&asset, [0, 9]).unwrap();
        assert!(w::undo(&data, &preview.id).await.is_err());
        assert_eq!(fs::read(&asset).unwrap(), [0, 9]);
        f.svn(Some(&f.publish), &["revert", "asset.uasset"]);
        let result = w::undo(&data, &preview.id).await.unwrap();
        assert!(result.error.is_none(), "{result:?}");
        assert_eq!(
            fs::read_to_string(PathBuf::from(&f.publish).join("text.txt")).unwrap(),
            "base\n"
        );
        assert!(!PathBuf::from(&f.publish).join("new.txt").exists());
        assert!(f.svn(Some(&f.publish), &["status"]).trim().is_empty());
    });
}
#[test]
fn legacy_migration_is_idempotent_and_preserves_original_data() {
    let f = Fixture::new();
    let data = f.temp.join("data");
    let original = serde_json::json!({"id":"old-id","name":"old","workspacePath":f.dev,"createdAt":"2026-01-01T00:00:00Z","patch":"Index: text.txt\n","files":["text.txt"],"hunkCount":1});
    assert_eq!(
        stash::migrate_legacy(&data, vec![original.clone()]).unwrap(),
        ["old-id"]
    );
    assert_eq!(
        stash::migrate_legacy(&data, vec![original.clone()]).unwrap(),
        ["old-id"]
    );
    let record = stash::read(&data, &format!("legacy-{}", w::digest(b"old-id"))).unwrap();
    assert_eq!(record.legacy, Some(original));
    assert!(record.identity.uuid.is_empty());
}

#[test]
fn directory_stash_restores_added_deleted_and_unversioned_subtrees() {
    let f = Fixture::new();
    let root = f.root();
    fs::create_dir_all(root.join("old/sub")).unwrap();
    fs::write(root.join("old/sub/asset.umap"), [0, 7, 9]).unwrap();
    f.svn(Some(&f.dev), &["add", "old"]);
    f.svn(Some(&f.dev), &["commit", "-m", "tree"]);
    f.svn(Some(&f.dev), &["update"]);
    f.svn(Some(&f.dev), &["delete", "old"]);
    for name in ["added", "untracked"] {
        fs::create_dir_all(root.join(format!("{name}/empty"))).unwrap();
        fs::write(root.join(format!("{name}/asset.umap")), [0, 8, 3]).unwrap();
    }
    f.svn(Some(&f.dev), &["add", "added"]);
    runtime().block_on(async {
        let info = w::identity(&f.dev).await.unwrap();
        let record = stash::create(
            &f.temp.join("data"),
            &f.dev,
            "trees",
            &["old".into(), "added".into(), "untracked".into()],
            &info.url,
        )
        .await
        .unwrap();
        assert_eq!(record.phase, "complete", "{record:?}");
        assert!(root.join("old/sub/asset.umap").exists());
        assert!(!root.join("added").exists());
        let result = stash::apply(&f.temp.join("data"), &f.dev, &record.id, true, &[])
            .await
            .unwrap();
        assert_eq!(result.phase, "popped", "{result:?}");
        assert!(!root.join("old").exists());
        for name in ["added", "untracked"] {
            assert_eq!(
                fs::read(root.join(format!("{name}/asset.umap"))).unwrap(),
                [0, 8, 3]
            );
            assert!(root.join(format!("{name}/empty")).is_dir());
        }
    });
}

#[test]
fn corrupt_payload_does_not_overwrite_or_consume_a_stash() {
    let f = Fixture::new();
    let data = f.temp.join("data");
    fs::write(f.root().join("asset.uasset"), [0, 9, 19]).unwrap();
    runtime().block_on(async {
        let info = w::identity(&f.dev).await.unwrap();
        let record = stash::create(&data, &f.dev, "asset", &["asset.uasset".into()], &info.url)
            .await
            .unwrap();
        let payload = data
            .join("stashes/v2")
            .join(&record.id)
            .join("payload")
            .join(record.nodes[0].working.as_ref().unwrap());
        fs::write(payload, "corrupt").unwrap();
        assert!(stash::apply(&data, &f.dev, &record.id, true, &[])
            .await
            .is_err());
        assert_eq!(
            fs::read(f.root().join("asset.uasset")).unwrap(),
            [0, 1, 255, 7]
        );
        assert_eq!(stash::read(&data, &record.id).unwrap().phase, "complete");
    });
}

#[test]
fn restoring_a_stashed_directory_deletion_protects_uncaptured_descendants() {
    let f = Fixture::new();
    f.seed_directory();
    let data = f.temp.join("data");
    f.svn(
        Some(&f.dev),
        &["propset", "svn:ignore", "local.user", "folder"],
    );
    f.svn(Some(&f.dev), &["commit", "-m", "ignore local files"]);
    f.svn(Some(&f.dev), &["delete", "folder"]);
    runtime().block_on(async {
        let info = w::identity(&f.dev).await.unwrap();
        let record = stash::create(&data, &f.dev, "remove tree", &["folder".into()], &info.url)
            .await
            .unwrap();
        assert_eq!(record.phase, "complete", "{record:?}");
        let ignored = f.root().join("folder/local.user");
        fs::write(&ignored, "ignored local file").unwrap();
        let error = stash::apply(&data, &f.dev, &record.id, true, &[])
            .await
            .unwrap_err();
        assert!(
            error.contains("Uncaptured item") && error.contains("folder/local.user"),
            "{error}"
        );
        assert_eq!(fs::read(&ignored).unwrap(), b"ignored local file");
        fs::remove_file(ignored).unwrap();

        fs::write(f.root().join("folder/new.txt"), "new repository file").unwrap();
        f.svn(Some(&f.dev), &["add", "folder/new.txt"]);
        f.svn(Some(&f.dev), &["commit", "-m", "later repository child"]);
        let error = stash::apply(&data, &f.dev, &record.id, true, &[])
            .await
            .unwrap_err();
        assert!(
            error.contains("Uncaptured item") && error.contains("folder/new.txt"),
            "{error}"
        );
        assert_eq!(
            fs::read(f.root().join("folder/new.txt")).unwrap(),
            b"new repository file"
        );
        assert_eq!(
            fs::read(f.root().join("folder/a.txt")).unwrap(),
            b"original-a"
        );
        assert_eq!(stash::read(&data, &record.id).unwrap().phase, "complete");
    });
}

#[test]
fn old_directory_only_stash_backs_up_its_original_clean_children() {
    let f = Fixture::new();
    f.seed_directory();
    let data = f.temp.join("data");
    f.svn(Some(&f.dev), &["delete", "folder"]);
    runtime().block_on(async {
        let info = w::identity(&f.dev).await.unwrap();
        let record = stash::create(
            &data,
            &f.dev,
            "old folder stash",
            &["folder".into()],
            &info.url,
        )
        .await
        .unwrap();
        assert!(record.nodes.iter().any(|node| node.path == "folder/a.txt"));
        let dir = data.join("stashes/v2").join(&record.id);
        let mut old = serde_json::to_value(&record).unwrap();
        old.as_object_mut().unwrap().remove("completeDeletions");
        old["nodes"]
            .as_array_mut()
            .unwrap()
            .retain(|node| node["path"] == "folder");
        w::atomic_json(&dir.join("manifest.json"), &old).unwrap();
        let popped = stash::apply(&data, &f.dev, &record.id, true, &[])
            .await
            .unwrap();
        assert_eq!(popped.phase, "popped", "{popped:?}");
        assert!(!f.root().join("folder").exists());
        let backup = fs::read_dir(dir.join("recovery"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert_eq!(fs::read(backup.join("1")).unwrap(), b"original-a");
    });
}

#[test]
fn externals_are_excluded_and_nested_working_copies_are_rejected() {
    let f = Fixture::new();
    f.svn(
        Some(&f.dev),
        &["propset", "svn:externals", "^/publish external", "."],
    );
    f.svn(Some(&f.dev), &["update"]);
    fs::write(f.root().join("external/text.txt"), "external edit\n").unwrap();
    runtime().block_on(async {
        assert!(w::ensure_owned(&f.dev, "external/text.txt").await.is_err());
        assert!(w::ensure_owned(&f.dev, "external/absent/asset.uasset")
            .await
            .is_err());
        assert!(
            stash::asset_stash_candidates(f.dev.clone(), vec!["external/text.txt".into()])
                .await
                .is_err()
        );
        assert!(!w::local_status(&f.dev, false)
            .await
            .unwrap()
            .iter()
            .any(|s| s.path == "external/text.txt"));
        assert_eq!(
            fs::read_to_string(f.root().join("external/text.txt")).unwrap(),
            "external edit\n"
        );
    });
}

#[cfg(windows)]
#[test]
fn locked_assets_retain_working_data_and_recovery_records() {
    use std::os::windows::fs::OpenOptionsExt;
    let f = Fixture::new();
    let data = f.temp.join("data");
    let asset = f.root().join("asset.uasset");
    fs::write(&asset, [0, 31, 41]).unwrap();
    runtime().block_on(async {
        let info = w::identity(&f.dev).await.unwrap();
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&asset)
            .unwrap();
        assert!(
            stash::create(&data, &f.dev, "locked", &["asset.uasset".into()], &info.url)
                .await
                .is_err()
        );
        drop(lock);
        assert_eq!(fs::read(&asset).unwrap(), [0, 31, 41]);
        let record = stash::create(
            &data,
            &f.dev,
            "unlocked",
            &["asset.uasset".into()],
            &info.url,
        )
        .await
        .unwrap();
        assert_eq!(record.phase, "complete");
        // Read sharing permits recovery capture, but denies replacement of the open file.
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&asset)
            .unwrap();
        let result = stash::apply(&data, &f.dev, &record.id, true, &[])
            .await
            .unwrap();
        assert_eq!(result.phase, "partial", "{result:?}");
        drop(lock);
        assert_eq!(fs::read(&asset).unwrap(), [0, 1, 255, 7]);
        assert!(data
            .join("stashes/v2")
            .join(&record.id)
            .join("recovery")
            .is_dir());
        assert_eq!(stash::read(&data, &record.id).unwrap().phase, "partial");
    });
}

#[test]
fn migrated_legacy_patch_and_unversioned_file_can_be_restored() {
    use base64::Engine;
    let f = Fixture::new();
    let data = f.temp.join("data");
    fs::write(f.root().join("text.txt"), "legacy work\n").unwrap();
    let patch = f.svn(Some(&f.dev), &["diff", "text.txt"]);
    f.svn(Some(&f.dev), &["revert", "text.txt"]);
    let original = serde_json::json!({"id":"restore-old","workspacePath":f.dev,"patch":patch,"unversionedFiles":[{"path":"legacy.txt","kind":"file","contentBase64":base64::engine::general_purpose::STANDARD.encode(b"legacy new\n")}]});
    stash::migrate_legacy(&data, vec![original]).unwrap();
    runtime().block_on(async {
        let result = stash::apply(
            &data,
            &f.dev,
            &format!("legacy-{}", w::digest(b"restore-old")),
            true,
            &[],
        )
        .await
        .unwrap();
        assert_eq!(result.phase, "popped", "{result:?}");
        assert_eq!(
            fs::read_to_string(f.root().join("text.txt")).unwrap(),
            "legacy work\n"
        );
        assert_eq!(
            fs::read_to_string(f.root().join("legacy.txt")).unwrap(),
            "legacy new\n"
        );
    });
}

#[test]
fn switched_subtrees_are_reported_as_an_incomplete_result() {
    let f = Fixture::new();
    fs::create_dir(f.root().join("sub")).unwrap();
    f.svn(Some(&f.dev), &["add", "sub"]);
    f.svn(Some(&f.dev), &["commit", "-m", "add subtree"]);
    f.svn(
        Some(&f.dev),
        &[
            "switch",
            "--ignore-ancestry",
            &format!("{}/publish", f.url),
            "sub",
        ],
    );
    runtime().block_on(async {
        let result = w::outcome(&f.dev, "switch", Ok(String::new())).await;
        assert!(
            result.error.as_ref().is_some_and(|e| e.contains("sub")),
            "{result:?}"
        );
    });
}

#[test]
fn property_conflicts_require_manual_resolution_and_are_reported() {
    let f = Fixture::new();
    f.svn(Some(&f.dev), &["propset", "custom", "dev", "text.txt"]);
    f.svn(Some(&f.dev), &["commit", "-m", "dev property"]);
    f.svn(
        Some(&f.publish),
        &["propset", "custom", "publish", "text.txt"],
    );
    f.svn(Some(&f.publish), &["commit", "-m", "publish property"]);
    f.svn(Some(&f.publish), &["update"]);
    runtime().block_on(async {
        let plan = w::repository_preview(f.publish.clone(), format!("{}/dev", f.url), Some(4))
            .await
            .unwrap();
        let result = w::execute_plan(&f.temp.join("data"), &plan.id)
            .await
            .unwrap();
        assert_eq!(result.conflicts, ["text.txt"]);
        let conflicts = w::repository_conflicts(f.publish.clone()).await.unwrap();
        assert_eq!(conflicts[0].kind, "property");
        assert!(w::resolve(
            &f.temp.join("data"),
            &f.publish,
            "text.txt",
            "mine-full",
            &format!("{}/publish", f.url)
        )
        .await
        .is_err());
        let result = w::resolve(
            &f.temp.join("data"),
            &f.publish,
            "text.txt",
            "working",
            &format!("{}/publish", f.url),
        )
        .await
        .unwrap();
        assert!(result.error.is_none(), "{result:?}");
        assert!(result.conflicts.is_empty());
        assert!(f
            .svn(Some(&f.publish), &["propget", "custom", "text.txt"])
            .contains("publish"));
    });
}

#[test]
fn subdirectory_stash_does_not_capture_a_same_named_file_at_the_root() {
    let f = Fixture::new();
    let sub = f.root().join("sub");
    fs::create_dir(&sub).unwrap();
    fs::write(sub.join("text.txt"), "sub base\n").unwrap();
    f.svn(Some(&f.dev), &["add", "sub"]);
    f.svn(Some(&f.dev), &["commit", "-m", "add subdirectory file"]);
    fs::write(f.root().join("text.txt"), "unrelated root edit\n").unwrap();
    fs::write(sub.join("text.txt"), "sub edit\n").unwrap();
    runtime().block_on(async {
        let info = w::identity(&f.dev).await.unwrap();
        let record = stash::create(
            &f.temp.join("data"),
            &sub.to_string_lossy(),
            "sub",
            &["text.txt".into()],
            &info.url,
        )
        .await
        .unwrap();
        assert_eq!(record.phase, "complete", "{record:?}");
        assert_eq!(record.nodes[0].path, "sub/text.txt");
        assert_eq!(
            fs::read_to_string(f.root().join("text.txt")).unwrap(),
            "unrelated root edit\n"
        );
        assert_eq!(
            fs::read_to_string(sub.join("text.txt")).unwrap(),
            "sub base\n"
        );
        let result = stash::apply(
            &f.temp.join("data"),
            &sub.to_string_lossy(),
            &record.id,
            false,
            &[],
        )
        .await
        .unwrap();
        assert_eq!(result.phase, "complete", "{result:?}");
        assert_eq!(
            fs::read_to_string(sub.join("text.txt")).unwrap(),
            "sub edit\n"
        );
    });
}

#[test]
fn binary_conflict_resolution_preserves_both_versions_before_selecting_incoming() {
    let f = Fixture::new();
    fs::write(f.root().join("asset.uasset"), [0, 14, 24]).unwrap();
    f.svn(Some(&f.dev), &["commit", "-m", "dev asset"]);
    fs::write(PathBuf::from(&f.publish).join("asset.uasset"), [0, 34, 44]).unwrap();
    f.svn(Some(&f.publish), &["commit", "-m", "publish asset"]);
    f.svn(Some(&f.publish), &["update"]);
    runtime().block_on(async {
        let data = f.temp.join("data");
        let plan = w::repository_preview(f.publish.clone(), format!("{}/dev", f.url), Some(4))
            .await
            .unwrap();
        let result = w::execute_plan(&data, &plan.id).await.unwrap();
        assert_eq!(result.conflicts, ["asset.uasset"]);
        let conflicts = w::repository_conflicts(f.publish.clone()).await.unwrap();
        assert!(conflicts[0].versions.iter().all(|v| v.text.is_none()));
        let result = w::resolve(
            &data,
            &f.publish,
            "asset.uasset",
            "theirs-full",
            &format!("{}/publish", f.url),
        )
        .await
        .unwrap();
        assert!(result.error.is_none(), "{result:?}");
        assert_eq!(
            fs::read(PathBuf::from(&f.publish).join("asset.uasset")).unwrap(),
            [0, 14, 24]
        );
        let backup = fs::read_dir(data.join("recovery"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(backup.join("manifest.json")).unwrap()).unwrap();
        assert!(!manifest["artifacts"].as_array().unwrap().is_empty());
        for entry in manifest["artifacts"].as_array().unwrap() {
            let saved = backup.join(entry["backup"].as_str().unwrap());
            assert_eq!(
                stash::hash_file(&saved).unwrap(),
                entry["hash"].as_str().unwrap()
            );
        }
    });
}

#[test]
fn external_conflict_status_is_visible_without_crossing_resolution_boundaries() {
    let f = Fixture::new();
    let external_url = format!("{}/publish", f.url);
    f.svn(
        Some(&f.dev),
        &[
            "propset",
            "svn:externals",
            &format!("{external_url} external"),
            ".",
        ],
    );
    f.svn(Some(&f.dev), &["update"]);
    let external = f.root().join("external");
    fs::write(external.join("text.txt"), "local external\n").unwrap();
    fs::write(
        PathBuf::from(&f.publish).join("text.txt"),
        "incoming external\n",
    )
    .unwrap();
    f.svn(Some(&f.publish), &["commit", "-m", "external fixture"]);
    f.svn(Some(&f.dev), &["update", "--accept", "postpone"]);
    let before = fs::read(external.join("text.txt")).unwrap();
    runtime().block_on(async {
        let status = crate::svn::status(&f.dev).await.unwrap();
        assert!(status.iter().any(|entry| entry.path == "external/text.txt"
            && entry.status_code == "conflicted"), "{status:?}");
        // Root conflict details deliberately exclude separate external working copies.
        assert!(w::repository_conflicts(f.dev.clone())
            .await
            .unwrap()
            .is_empty());
        let details = w::repository_conflicts(external.to_string_lossy().into_owned())
            .await
            .unwrap();
        assert_eq!(details.len(), 1);
        assert_eq!(details[0].path, "text.txt");
        assert_eq!(details[0].kind, "content");
        assert!(
            w::repository_conflict_detail(f.dev.clone(), "external/text.txt".into())
                .await
                .is_err()
        );
        assert!(w::repository_conflict_detail(
            external.to_string_lossy().into_owned(),
            "text.txt".into()
        )
        .await
        .unwrap()
        .conflict
        .is_some());
        assert_eq!(fs::read(external.join("text.txt")).unwrap(), before);
    });
}

#[test]
fn selected_conflict_details_only_query_the_selected_node_without_a_working_copy_scan() {
    let f = Fixture::new();
    f.seed_directory();
    let observer = f
        .temp
        .join("detail-producer")
        .to_string_lossy()
        .into_owned();
    f.svn(None, &["checkout", &format!("{}/dev", f.url), &observer]);
    for file in ["text.txt", "folder/a.txt"] {
        fs::write(Path::new(&observer).join(file), "incoming\n").unwrap();
        fs::write(f.root().join(file), "local\n").unwrap();
    }
    fs::write(Path::new(&observer).join("asset.uasset"), [0, 9, 255]).unwrap();
    fs::write(f.root().join("asset.uasset"), [0, 4, 255]).unwrap();
    f.svn(Some(&observer), &["commit", "-m", "detail fixture"]);
    f.svn(Some(&f.dev), &["update", "--accept", "postpone"]);
    let before = f.svn(Some(&f.dev), &["status", "--xml"]);
    let bytes = fs::read(f.root().join("asset.uasset")).unwrap();
    runtime().block_on(async {
        crate::svn::capture_commands(&f.dev);
        let result = w::repository_conflict_detail(f.dev.clone(), "text.txt".into())
            .await
            .unwrap();
        assert_eq!(result.conflict.unwrap().path, "text.txt");
        let commands = crate::svn::take_commands(&f.dev);
        let status: Vec<_> = commands.iter().filter(|args| args[0] == "status").collect();
        assert_eq!(status.len(), 1, "{commands:?}");
        assert_eq!(
            status[0].as_slice(),
            [
                "status",
                "--xml",
                "--ignore-externals",
                "--depth",
                "empty",
                "--",
                "text.txt@"
            ]
        );
        assert!(
            commands
                .iter()
                .all(|args| ["info", "status"].contains(&args[0].as_str())
                    && [".", "text.txt@"].contains(&args.last().unwrap().as_str())),
            "{commands:?}"
        );
        let sub = w::repository_conflict_detail(
            f.root().join("folder").to_string_lossy().into_owned(),
            "a.txt".into(),
        )
        .await
        .unwrap();
        assert_eq!(sub.conflict.unwrap().path, "folder/a.txt");
        let binary = w::repository_conflict_detail(f.dev.clone(), "asset.uasset".into())
            .await
            .unwrap()
            .conflict
            .unwrap();
        assert!(binary.versions.iter().all(|v| v.text.is_none()));
        assert!(
            w::repository_conflict_detail(f.dev.clone(), "delete.txt".into())
                .await
                .unwrap()
                .conflict
                .is_none()
        );
        for invalid in ["../outside", ".svn/wc.db", "folder/../text.txt"] {
            assert!(w::repository_conflict_detail(f.dev.clone(), invalid.into())
                .await
                .is_err());
        }
    });
    assert_eq!(
        w::canonical_xml_fingerprint(&f.svn(Some(&f.dev), &["status", "--xml"])).unwrap(),
        w::canonical_xml_fingerprint(&before).unwrap()
    );
    assert_eq!(fs::read(f.root().join("asset.uasset")).unwrap(), bytes);
}

#[test]
fn selected_conflict_details_include_directory_tree_and_root_property_conflicts() {
    let f = Fixture::new();
    f.seed_directory();
    let observer = f
        .temp
        .join("directory-conflict-producer")
        .to_string_lossy()
        .into_owned();
    f.svn(None, &["checkout", &format!("{}/dev", f.url), &observer]);
    f.svn(Some(&observer), &["propset", "custom", "incoming", "."]);
    f.svn(Some(&observer), &["delete", "folder"]);
    f.svn(Some(&observer), &["commit", "-m", "directory fixture"]);
    f.svn(Some(&f.dev), &["propset", "custom", "local", "."]);
    fs::write(f.root().join("folder/a.txt"), "local directory edit\n").unwrap();
    f.svn(Some(&f.dev), &["update", "--accept", "postpone"]);
    runtime().block_on(async {
        let tree = w::repository_conflict_detail(f.dev.clone(), "folder".into())
            .await
            .unwrap()
            .conflict
            .unwrap();
        assert_eq!(tree.path, "folder");
        assert_eq!(tree.kind, "tree");
        let metadata = tree.summary.as_ref().unwrap();
        assert_eq!(metadata.node_kind, "dir");
        assert!(metadata.exists);
        assert_eq!(metadata.local_kind, "dir");
        assert_eq!(metadata.action, "delete");
        assert_eq!(metadata.operation, "update");
        let preview = crate::conflict_review::conflict_children(
            f.dev.clone(),
            "folder".into(),
            "local".into(),
        )
        .await
        .unwrap();
        assert!(preview.entries.iter().any(|e| e.name == "a.txt"));
        assert!(!preview.truncated);
        assert!(crate::conflict_review::conflict_children(
            f.dev.clone(),
            "folder".into(),
            "incoming".into()
        )
        .await
        .is_err());
        let property = w::repository_conflict_detail(f.dev.clone(), ".".into())
            .await
            .unwrap()
            .conflict
            .unwrap();
        assert_eq!(property.path, ".");
        assert_eq!(property.kind, "property");
        assert_eq!(property.summary.as_ref().unwrap().node_kind, "dir");
    });
    assert_eq!(
        fs::read_to_string(f.root().join("folder/a.txt")).unwrap(),
        "local directory edit\n"
    );
}

#[test]
fn conflict_directory_previews_are_explicit_scoped_and_revision_pinned() {
    let f = Fixture::new();
    f.svn(
        None,
        &[
            "mkdir",
            &format!("{}/dev/Incoming", f.url),
            "-m",
            "incoming directory",
        ],
    );
    fs::create_dir(f.root().join("Incoming")).unwrap();
    fs::write(f.root().join("Incoming/local.txt"), "local bytes\n").unwrap();
    f.svn(Some(&f.dev), &["update", "--accept", "postpone"]);
    let before = f.svn(Some(&f.dev), &["status", "--xml"]);
    runtime().block_on(async {
        let conflict = w::repository_conflict_detail(f.dev.clone(), "Incoming".into())
            .await
            .unwrap()
            .conflict
            .unwrap();
        let summary = conflict.summary.unwrap();
        assert_eq!(summary.action, "add");
        assert_eq!(summary.reason, "unversioned");
        assert_eq!(summary.local_kind, "dir");
        let incoming = summary.incoming.unwrap();
        crate::svn::capture_commands(&f.dev);
        let remote = crate::conflict_review::conflict_children(
            f.dev.clone(),
            "Incoming".into(),
            "incoming".into(),
        )
        .await
        .unwrap();
        assert!(remote.entries.is_empty());
        let commands = crate::svn::take_commands(&f.dev);
        let list: Vec<_> = commands.iter().filter(|args| args[0] == "list").collect();
        assert_eq!(list.len(), 1);
        assert_eq!(
            list[0].last().unwrap(),
            &format!("{}@{}", incoming.url, incoming.revision)
        );
        assert!(list[0]
            .windows(2)
            .any(|pair| pair == ["-r", &incoming.revision.to_string()]));
        assert!(commands
            .iter()
            .all(|args| !["update", "resolve", "revert", "switch"].contains(&args[0].as_str())));
        assert_eq!(
            w::canonical_xml_fingerprint(&f.svn(Some(&f.dev), &["status", "--xml"])).unwrap(),
            w::canonical_xml_fingerprint(&before).unwrap()
        );
        for n in 0..205 {
            fs::write(
                f.root().join(format!("Incoming/generated-{n}.txt")),
                "fixture",
            )
            .unwrap();
        }
        let before_local = f.svn(Some(&f.dev), &["status", "--xml"]);
        let local = crate::conflict_review::conflict_children(
            f.dev.clone(),
            "Incoming".into(),
            "local".into(),
        )
        .await
        .unwrap();
        assert_eq!(local.entries.len(), 200);
        assert!(local.truncated);
        assert_eq!(
            w::canonical_xml_fingerprint(&f.svn(Some(&f.dev), &["status", "--xml"])).unwrap(),
            w::canonical_xml_fingerprint(&before_local).unwrap()
        );
        assert!(crate::conflict_review::conflict_children(
            f.dev.clone(),
            "../outside".into(),
            "local".into()
        )
        .await
        .is_err());
    });
    assert_eq!(
        fs::read_to_string(f.root().join("Incoming/local.txt")).unwrap(),
        "local bytes\n"
    );
}

#[test]
fn conflict_resolution_returns_an_exact_status_patch_and_keeps_other_conflicts() {
    let f = Fixture::new();
    fs::write(Path::new(&f.publish).join("asset.uasset"), [0, 4, 255]).unwrap();
    f.svn(
        Some(&f.publish),
        &["propset", "custom", "incoming", "text.txt"],
    );
    f.svn(Some(&f.publish), &["commit", "-m", "incoming conflict"]);
    f.svn(Some(&f.dev), &["propset", "custom", "local", "text.txt"]);
    fs::write(f.root().join("asset.uasset"), [0, 5, 255]).unwrap();
    f.svn(Some(&f.dev), &["commit", "-m", "local conflict"]);
    f.svn(Some(&f.dev), &["update"]);
    // Apply a property change with the existing fixture merge machinery.
    runtime().block_on(async {
        let plan = w::repository_preview(f.dev.clone(), format!("{}/publish", f.url), Some(4))
            .await
            .unwrap();
        w::execute_plan(&f.temp.join("data"), &plan.id)
            .await
            .unwrap();
        crate::svn::capture_commands(&f.dev);
        let result = w::resolve(
            &f.temp.join("data"),
            &f.dev,
            "text.txt",
            "working",
            &format!("{}/dev", f.url),
        )
        .await
        .unwrap();
        assert!(result.error.is_none(), "{result:?}");
        let patch = result.status.unwrap();
        assert_eq!(patch.workspace, f.dev);
        assert_eq!(patch.paths, ["text.txt"]);
        assert!(patch.subtrees.is_empty());
        assert!(patch
            .entries
            .iter()
            .all(|e| e.path == "text.txt" && e.prop_status != "conflicted"));
        let commands = crate::svn::take_commands(&f.dev);
        assert!(commands
            .iter()
            .filter(|args| args[0] == "status")
            .all(|args| args.last().is_some_and(|s| s == "text.txt@")
                && args.windows(2).any(|p| p == ["--depth", "empty"])));
        let remaining = w::repository_conflict_detail(f.dev.clone(), "asset.uasset".into())
            .await
            .unwrap();
        assert!(remaining.conflict.is_some());
    });
}

#[test]
fn conflict_resolution_from_a_subworkspace_maps_patch_paths_and_rejects_outside_targets() {
    let f = Fixture::new();
    f.seed_directory();
    let observer = f
        .temp
        .join("subworkspace-producer")
        .to_string_lossy()
        .into_owned();
    f.svn(None, &["checkout", &format!("{}/dev", f.url), &observer]);
    f.svn(
        Some(&observer),
        &["propset", "custom", "incoming", "folder/a.txt"],
    );
    f.svn(Some(&observer), &["commit", "-m", "subworkspace incoming"]);
    f.svn(
        Some(&f.dev),
        &["propset", "custom", "local", "folder/a.txt"],
    );
    f.svn(Some(&f.dev), &["update", "--accept", "postpone"]);
    let sub = f.root().join("folder").to_string_lossy().into_owned();
    runtime().block_on(async {
        let outside = w::resolve(
            &f.temp.join("data"),
            &sub,
            "text.txt",
            "working",
            &format!("{}/dev", f.url),
        )
        .await
        .unwrap_err();
        assert!(outside.contains("outside this workspace"));
        let result = w::resolve(
            &f.temp.join("data"),
            &sub,
            "folder/a.txt",
            "working",
            &format!("{}/dev", f.url),
        )
        .await
        .unwrap();
        assert!(result.error.is_none(), "{result:?}");
        let patch = result.status.unwrap();
        assert_eq!(patch.workspace, sub);
        assert_eq!(patch.expected_url, format!("{}/dev/folder", f.url));
        assert_eq!(patch.paths, ["a.txt"]);
        assert!(patch.entries.iter().all(|e| e.path == "a.txt"));
        assert_eq!(
            fs::read_to_string(f.root().join("folder/a.txt")).unwrap(),
            "original-a"
        );
    });
}

#[test]
fn tree_conflicts_are_exposed_and_manual_resolution_keeps_the_working_file() {
    let f = Fixture::new();
    f.svn(Some(&f.dev), &["delete", "text.txt"]);
    f.svn(Some(&f.dev), &["commit", "-m", "delete source file"]);
    fs::write(PathBuf::from(&f.publish).join("text.txt"), "keep publish\n").unwrap();
    f.svn(Some(&f.publish), &["commit", "-m", "edit target file"]);
    f.svn(Some(&f.publish), &["update"]);
    runtime().block_on(async {
        let data = f.temp.join("data");
        let plan = w::repository_preview(f.publish.clone(), format!("{}/dev", f.url), Some(4))
            .await
            .unwrap();
        let result = w::execute_plan(&data, &plan.id).await.unwrap();
        assert_eq!(result.conflicts, ["text.txt"]);
        let conflicts = w::repository_conflicts(f.publish.clone()).await.unwrap();
        assert_eq!(conflicts[0].kind, "tree");
        let result = w::resolve(
            &data,
            &f.publish,
            "text.txt",
            "working",
            &format!("{}/publish", f.url),
        )
        .await
        .unwrap();
        assert!(result.error.is_none(), "{result:?}");
        assert!(result.conflicts.is_empty());
        assert_eq!(
            fs::read_to_string(PathBuf::from(&f.publish).join("text.txt")).unwrap(),
            "keep publish\n"
        );
    });
}

#[test]
fn unversioned_delete_rechecks_all_targets_and_protects_nested_repositories() {
    let f = Fixture::new();
    fs::write(f.root().join("local.uasset"), [0, 99]).unwrap();
    fs::create_dir_all(f.root().join("nested/.git")).unwrap();
    runtime().block_on(async {
        assert!(crate::delete_unversioned(
            f.dev.clone(),
            vec!["local.uasset".into(), "text.txt".into()]
        )
        .await
        .is_err());
        assert!(f.root().join("local.uasset").exists());
        assert!(f.root().join("text.txt").exists());
        assert!(
            crate::delete_unversioned(f.dev.clone(), vec!["nested".into()])
                .await
                .is_err()
        );
        assert!(f.root().join("nested/.git").is_dir());
        crate::delete_unversioned(f.dev.clone(), vec!["local.uasset".into()])
            .await
            .unwrap();
        assert!(!f.root().join("local.uasset").exists());
    });
}

#[test]
fn overwrite_confirmation_tracks_property_changes_on_an_added_asset() {
    let f = Fixture::new();
    let data = f.temp.join("data");
    fs::write(f.root().join("new.uasset"), [0, 8, 16]).unwrap();
    f.svn(Some(&f.dev), &["add", "new.uasset"]);
    f.svn(Some(&f.dev), &["propset", "custom", "stash", "new.uasset"]);
    runtime().block_on(async {
        let info = w::identity(&f.dev).await.unwrap();
        let record = stash::create(
            &data,
            &f.dev,
            "added props",
            &["new.uasset".into()],
            &info.url,
        )
        .await
        .unwrap();
        assert_eq!(record.phase, "complete");
        fs::write(f.root().join("new.uasset"), [0, 8, 16]).unwrap();
        f.svn(Some(&f.dev), &["add", "new.uasset"]);
        f.svn(
            Some(&f.dev),
            &["propset", "custom", "local first", "new.uasset"],
        );
        let dir = data.join("stashes/v2").join(&record.id);
        let before = stash::collisions(&dir, &record, &info).await.unwrap();
        assert_eq!(before.len(), 1);
        f.svn(
            Some(&f.dev),
            &["propset", "custom", "local changed again", "new.uasset"],
        );
        assert!(stash::apply(&data, &f.dev, &record.id, true, &before)
            .await
            .is_err());
        assert!(f
            .svn(Some(&f.dev), &["propget", "custom", "new.uasset"])
            .contains("local changed again"));
        assert_eq!(stash::read(&data, &record.id).unwrap().phase, "complete");
    });
}

#[test]
fn file_menu_details_reject_traversal_and_distinguish_binary_and_text() {
    let f = Fixture::new();
    runtime().block_on(async {
        let text = crate::file_actions::workspace_item_details(f.dev.clone(), "text.txt".into())
            .await
            .unwrap();
        assert_eq!(text.kind, "file");
        assert!(text.exists && !text.binary);
        assert!(text.history_url.unwrap().ends_with("/dev/text.txt"));
        let asset =
            crate::file_actions::workspace_item_details(f.dev.clone(), "asset.uasset".into())
                .await
                .unwrap();
        assert!(asset.binary);
        assert!(
            crate::file_actions::workspace_item_details(f.dev.clone(), "../repository".into())
                .await
                .is_err()
        );
    });
}

#[test]
fn svn_ignore_preserves_prior_patterns_and_does_not_hide_tracked_changes() {
    let f = Fixture::new();
    fs::write(f.root().join("new[one].tmp"), "untracked").unwrap();
    fs::write(f.root().join("new.txt"), "untracked").unwrap();
    fs::write(f.root().join("text.txt"), "tracked edit\n").unwrap();
    f.svn(
        Some(&f.dev),
        &["propset", "svn:ignore", "existing-pattern", "."],
    );
    runtime().block_on(async {
        let url = format!("{}/dev", f.url);
        assert!(
            crate::file_actions::ignore(&f.dev, "new[one].tmp", false, "file:///wrong/branch")
                .await
                .is_err()
        );
        assert!(crate::file_actions::ignore(&f.dev, "text.txt", false, &url)
            .await
            .is_err());
        crate::file_actions::ignore(&f.dev, "new[one].tmp", false, &url)
            .await
            .unwrap();
        let status = f.svn(Some(&f.dev), &["status", "--no-ignore", "new[one].tmp"]);
        assert!(status.lines().any(|line| line.starts_with('I')), "{status}");
        crate::file_actions::ignore(&f.dev, "new.txt", true, &url)
            .await
            .unwrap();
        let prop = f.svn(Some(&f.dev), &["propget", "svn:ignore", "."]);
        assert!(prop.contains("existing-pattern") && prop.contains("*.txt"));
        let status = f.svn(Some(&f.dev), &["status", "text.txt"]);
        assert!(status.lines().any(|line| line.starts_with('M')), "{status}");
    });
}

#[test]
fn patch_export_round_trips_text_and_properties_and_refuses_binary_or_overwrite() {
    let f = Fixture::new();
    fs::write(f.root().join("text.txt"), "patched version\n").unwrap();
    fs::write(f.root().join("new@.txt"), "new text\n").unwrap();
    f.svn(Some(&f.dev), &["propset", "custom", "root-value", "."]);
    runtime().block_on(async {
        let destination = f.temp.join("changes.patch");
        let files = vec![".".into(), "text.txt".into(), "new@.txt".into()];
        let url = format!("{}/dev", f.url);
        assert!(crate::file_actions::export_patch(
            &f.dev,
            &files,
            &destination,
            "file:///wrong/branch"
        )
        .await
        .is_err());
        assert!(!destination.exists());
        crate::file_actions::export_patch(&f.dev, &files, &destination, &url)
            .await
            .unwrap();
        let patch = fs::read_to_string(&destination).unwrap();
        crate::svn::apply_patch(&f.publish, &patch, false)
            .await
            .unwrap();
        assert_eq!(
            fs::read_to_string(PathBuf::from(&f.publish).join("text.txt")).unwrap(),
            "patched version\n"
        );
        assert_eq!(
            fs::read_to_string(PathBuf::from(&f.publish).join("new@.txt")).unwrap(),
            "new text\n"
        );
        assert!(f
            .svn(Some(&f.publish), &["propget", "custom", "."])
            .contains("root-value"));
        assert!(
            crate::file_actions::export_patch(&f.dev, &files, &destination, &url)
                .await
                .is_err()
        );
        assert_eq!(fs::read_to_string(&destination).unwrap(), patch);
        let binary_target = f.temp.join("binary.patch");
        assert!(crate::file_actions::export_patch(
            &f.dev,
            &["asset.uasset".into()],
            &binary_target,
            &url
        )
        .await
        .is_err());
        assert!(!binary_target.exists());
        let mut bad_utf8 = vec![b'a'; 9000];
        bad_utf8.push(255);
        fs::write(f.root().join("invalid.txt"), bad_utf8).unwrap();
        assert!(crate::file_actions::export_patch(
            &f.dev,
            &["invalid.txt".into()],
            &binary_target,
            &url
        )
        .await
        .is_err());
        assert!(!binary_target.exists());
    });
}

#[test]
fn discard_folder_selection_preserves_other_panel_and_hidden_changes_without_backups() {
    let f = Fixture::new();
    f.seed_directory();
    runtime().block_on(async {
        fs::write(f.root().join("folder/a.txt"), "changed-a").unwrap();
        fs::write(f.root().join("folder/b.uasset"), [0, 99, 254]).unwrap();
        fs::write(f.root().join("folder/hidden.txt"), "hidden-change").unwrap();
        fs::write(f.root().join("text.txt"), "other-panel").unwrap();
        f.svn(
            Some(&f.dev),
            &["propset", "custom", "saved-property", "folder"],
        );
        let selected = vec![
            "folder".into(),
            "folder/a.txt".into(),
            "folder/b.uasset".into(),
        ];
        let preview = crate::discard::preview(&f.dev, &selected, &format!("{}/dev", f.url))
            .await
            .unwrap();
        assert_eq!(preview.nodes.len(), 3);
        let outcome = crate::discard::execute(&preview.id).await.unwrap();
        assert!(outcome.error.is_none(), "{:?}", outcome.error);
        assert_eq!(outcome.completed_paths.len(), 3);
        assert_eq!(
            fs::read(f.root().join("folder/b.uasset")).unwrap(),
            [0, 8, 255]
        );
        assert_eq!(
            fs::read_to_string(f.root().join("folder/a.txt")).unwrap(),
            "original-a"
        );
        assert_eq!(
            fs::read_to_string(f.root().join("folder/hidden.txt")).unwrap(),
            "hidden-change"
        );
        assert_eq!(
            fs::read_to_string(f.root().join("text.txt")).unwrap(),
            "other-panel"
        );
        assert!(f
            .svn(Some(&f.dev), &["proplist", "folder"])
            .trim()
            .is_empty());
        assert!(!f.temp.join("data").exists());
        let patch = outcome
            .status
            .as_ref()
            .expect("scoped status must be available");
        assert!(patch.subtrees.is_empty());
        assert_eq!(
            patch.paths,
            [".", "folder", "folder/a.txt", "folder/b.uasset"]
        );
        assert!(patch.entries.is_empty());
        assert!(serde_json::to_value(&outcome)
            .unwrap()
            .get("recoveryPath")
            .is_none());
        assert!(crate::discard::execute(&preview.id).await.is_err());
    });
}

#[test]
fn discard_unversioned_directory_includes_all_contents_without_creating_backups() {
    let f = Fixture::new();
    runtime().block_on(async {
        fs::create_dir_all(f.root().join("new/sub/empty")).unwrap();
        fs::write(f.root().join("new/sub/synthetic.uasset"), [0, 255, 88]).unwrap();
        fs::write(f.root().join("new/ignored.tmp"), "included in deletion").unwrap();
        f.svn(
            Some(&f.dev),
            &["propset", "svn:global-ignores", "*.tmp", "."],
        );
        let preview = crate::discard::preview(&f.dev, &["new".into()], &format!("{}/dev", f.url))
            .await
            .unwrap();
        assert_eq!(preview.nodes.len(), 5);
        assert!(preview.nodes.iter().all(|n| n.remove));
        let outcome = crate::discard::execute(&preview.id).await.unwrap();
        assert!(outcome.error.is_none(), "{:?}", outcome.error);
        assert!(!f.root().join("new").exists());
        assert_eq!(outcome.completed_paths.len(), preview.nodes.len());
        assert!(!f.temp.join("data").exists());
        let patch = outcome
            .status
            .as_ref()
            .expect("scoped directory status must be available");
        assert_eq!(patch.subtrees, ["new"]);
        assert_eq!(patch.entries.len(), 1); // Root ignore property remains modified.
        assert_eq!(patch.entries[0].path, ".");
        assert_eq!(patch.entries[0].prop_status, "modified");
    });
}

#[test]
fn discard_added_and_deleted_directories_validate_subtree_scope() {
    let f = Fixture::new();
    f.seed_directory();
    runtime().block_on(async {
        fs::create_dir_all(f.root().join("added/empty")).unwrap();
        fs::write(f.root().join("added/file.txt"), "new-content").unwrap();
        f.svn(Some(&f.dev), &["add", "added"]);
        let url = format!("{}/dev", f.url);
        assert!(crate::discard::preview(&f.dev, &["added".into()], &url)
            .await
            .unwrap_err()
            .contains("requires selecting"));
        assert!(
            crate::discard::preview(&f.dev, &["added/file.txt".into()], &url)
                .await
                .unwrap_err()
                .contains("parent")
        );
        let preview = crate::discard::preview(
            &f.dev,
            &[
                "added".into(),
                "added/empty".into(),
                "added/file.txt".into(),
            ],
            &url,
        )
        .await
        .unwrap();
        let result = crate::discard::execute(&preview.id).await.unwrap();
        assert!(result.error.is_none(), "{:?}", result.error);
        assert!(!f.root().join("added").exists());
        f.svn(Some(&f.dev), &["delete", "folder"]);
        assert_eq!(
            crate::discard::preview(&f.dev, &["folder".into()], &url)
                .await
                .unwrap()
                .nodes
                .len(),
            4
        );
        let files = w::local_status(&f.dev, false)
            .await
            .unwrap()
            .into_iter()
            .filter(|s| s.path == "folder" || s.path.starts_with("folder/"))
            .map(|s| s.path)
            .collect::<Vec<_>>();
        let preview = crate::discard::preview(&f.dev, &files, &url).await.unwrap();
        let result = crate::discard::execute(&preview.id).await.unwrap();
        assert!(result.error.is_none(), "{:?}", result.error);
        assert_eq!(
            fs::read_to_string(f.root().join("folder/a.txt")).unwrap(),
            "original-a"
        );
        assert!(w::local_status(&f.dev, false).await.unwrap().is_empty());
    });
}

#[test]
fn discard_restores_missing_files_and_fully_selected_missing_directories() {
    let f = Fixture::new();
    f.seed_directory();
    runtime().block_on(async {
        fs::remove_file(f.root().join("text.txt")).unwrap();
        let url = format!("{}/dev", f.url);
        let preview = crate::discard::preview(&f.dev, &["text.txt".into()], &url)
            .await
            .unwrap();
        assert!(crate::discard::execute(&preview.id)
            .await
            .unwrap()
            .error
            .is_none());
        assert_eq!(
            fs::read_to_string(f.root().join("text.txt")).unwrap(),
            "base\n"
        );
        // Only remove the known, generated directory inside this test fixture.
        fs::remove_file(f.root().join("folder/a.txt")).unwrap();
        fs::remove_file(f.root().join("folder/b.uasset")).unwrap();
        fs::remove_file(f.root().join("folder/hidden.txt")).unwrap();
        fs::remove_dir(f.root().join("folder")).unwrap();
        let files = w::local_status(&f.dev, true)
            .await
            .unwrap()
            .into_iter()
            .filter(|s| s.path == "folder" || s.path.starts_with("folder/"))
            .map(|s| s.path)
            .collect::<Vec<_>>();
        let preview = crate::discard::preview(&f.dev, &files, &url).await.unwrap();
        let result = crate::discard::execute(&preview.id).await.unwrap();
        assert!(result.error.is_none(), "{:?}", result.error);
        assert_eq!(
            fs::read(f.root().join("folder/b.uasset")).unwrap(),
            [0, 8, 255]
        );
    });
}

#[test]
fn discard_rejects_post_preview_content_property_and_branch_changes() {
    let f = Fixture::new();
    runtime().block_on(async {
        let url = format!("{}/dev", f.url);
        fs::write(f.root().join("text.txt"), "first").unwrap();
        fs::write(f.root().join("asset.uasset"), [0, 77]).unwrap();
        let preview =
            crate::discard::preview(&f.dev, &["text.txt".into(), "asset.uasset".into()], &url)
                .await
                .unwrap();
        fs::write(f.root().join("text.txt"), "second").unwrap();
        assert!(crate::discard::execute(&preview.id).await.is_err());
        assert_eq!(fs::read(f.root().join("asset.uasset")).unwrap(), [0, 77]);
        let preview = crate::discard::preview(&f.dev, &["text.txt".into()], &url)
            .await
            .unwrap();
        f.svn(
            Some(&f.dev),
            &["propset", "custom", "after-preview", "text.txt"],
        );
        assert!(crate::discard::execute(&preview.id).await.is_err());
        assert_eq!(
            fs::read_to_string(f.root().join("text.txt")).unwrap(),
            "second"
        );
        let preview = crate::discard::preview(&f.dev, &["text.txt".into()], &url)
            .await
            .unwrap();
        f.svn(Some(&f.dev), &["switch", &format!("{}/publish", f.url)]);
        assert!(crate::discard::execute(&preview.id).await.is_err());
        assert_eq!(
            fs::read_to_string(f.root().join("text.txt")).unwrap(),
            "second"
        );
    });
}

#[test]
fn discard_rejects_unselected_disk_contents_nested_repositories_and_copy_history() {
    let f = Fixture::new();
    runtime().block_on(async {
        let url = format!("{}/dev", f.url);
        fs::create_dir(f.root().join("added")).unwrap();
        fs::write(f.root().join("added/tracked"), "tracked").unwrap();
        f.svn(Some(&f.dev), &["add", "added"]);
        fs::write(f.root().join("added/hidden.tmp"), "keep me").unwrap();
        assert!(
            crate::discard::preview(&f.dev, &["added".into(), "added/tracked".into()], &url)
                .await
                .is_err()
        );
        assert_eq!(
            fs::read_to_string(f.root().join("added/hidden.tmp")).unwrap(),
            "keep me"
        );
        fs::create_dir_all(f.root().join("new/nested/.git")).unwrap();
        assert!(crate::discard::preview(&f.dev, &["new".into()], &url)
            .await
            .unwrap_err()
            .contains("Nested repository"));
        f.svn(Some(&f.dev), &["copy", "text.txt", "copied.txt"]);
        assert!(
            crate::discard::preview(&f.dev, &["copied.txt".into()], &url)
                .await
                .is_err()
        );
        assert!(
            crate::discard::preview(&f.dev, &["../outside".into()], &url)
                .await
                .is_err()
        );
        assert!(
            crate::discard::preview(&f.dev, &[".svn/wc.db".into()], &url)
                .await
                .is_err()
        );
    });
}

#[test]
fn discard_subdirectory_workspace_and_root_properties_and_cancel() {
    let f = Fixture::new();
    f.seed_directory();
    runtime().block_on(async {
        fs::write(f.root().join("folder/a.txt"), "changed").unwrap();
        let sub = f.root().join("folder").to_string_lossy().into_owned();
        let url = format!("{}/dev/folder", f.url);
        assert_eq!(
            w::identity(&sub).await.unwrap(),
            w::identity(&f.dev).await.unwrap()
        );
        let preview = crate::discard::preview(&sub, &["a.txt".into()], &url)
            .await
            .unwrap();
        assert_eq!(preview.nodes[0].path, "folder/a.txt");
        crate::discard::cancel_workspace_discard(preview.id.clone()).unwrap();
        assert!(crate::discard::execute(&preview.id).await.is_err());
        assert_eq!(
            fs::read_to_string(f.root().join("folder/a.txt")).unwrap(),
            "changed"
        );
        let preview = crate::discard::preview(&sub, &["a.txt".into()], &url)
            .await
            .unwrap();
        assert!(crate::discard::execute(&preview.id)
            .await
            .unwrap()
            .error
            .is_none());
        f.svn(Some(&f.dev), &["propset", "custom", "root-property", "."]);
        fs::write(f.root().join("text.txt"), "keep-child").unwrap();
        let preview = crate::discard::preview(&f.dev, &[".".into()], &format!("{}/dev", f.url))
            .await
            .unwrap();
        assert_eq!(preview.nodes.len(), 1);
        assert!(crate::discard::execute(&preview.id)
            .await
            .unwrap()
            .error
            .is_none());
        assert_eq!(
            fs::read_to_string(f.root().join("text.txt")).unwrap(),
            "keep-child"
        );
    });
}

#[cfg(windows)]
#[test]
fn discard_locked_file_reports_partial_completion_without_creating_backups() {
    use std::os::windows::fs::OpenOptionsExt;
    let f = Fixture::new();
    runtime().block_on(async {
        fs::write(f.root().join("text.txt"), "changed-before-discard").unwrap();
        fs::write(f.root().join("locked.uasset"), [0, 1, 99]).unwrap();
        let preview = crate::discard::preview(
            &f.dev,
            &["text.txt".into(), "locked.uasset".into()],
            &format!("{}/dev", f.url),
        )
        .await
        .unwrap();
        let _lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(f.root().join("locked.uasset"))
            .unwrap();
        let outcome = crate::discard::execute(&preview.id).await.unwrap();
        assert!(outcome.error.is_some());
        assert!(outcome.completed_paths.contains(&"text.txt".to_string()));
        assert!(!outcome
            .completed_paths
            .contains(&"locked.uasset".to_string()));
        assert_eq!(
            fs::read_to_string(f.root().join("text.txt")).unwrap(),
            "base\n"
        );
        assert_eq!(
            fs::read(f.root().join("locked.uasset")).unwrap(),
            [0, 1, 99]
        );
        assert!(!f.temp.join("data").exists());
        assert!(!f.root().join("recovery").exists());
        let patch = outcome
            .status
            .as_ref()
            .expect("partial failure must still refresh status");
        assert_eq!(patch.entries.len(), 1);
        assert_eq!(patch.entries[0].path, "locked.uasset");
        assert_eq!(patch.entries[0].status_code, "unversioned");
    });
}

#[test]
fn discard_protects_hidden_paths_and_does_not_depend_on_backup_storage() {
    let f = Fixture::new();
    f.seed_directory();
    runtime().block_on(async {
        let url = format!("{}/dev", f.url);
        f.svn(Some(&f.dev), &["delete", "folder"]);
        assert!(crate::discard::preview_workspace_discard(
            f.dev.clone(),
            vec!["folder".into()],
            url.clone(),
            vec!["folder/a.txt".into()]
        )
        .await
        .is_err());
        fs::create_dir_all(f.root().join("new/sub")).unwrap();
        fs::write(f.root().join("new/sub/keep.txt"), "protected").unwrap();
        assert!(crate::discard::preview_workspace_discard(
            f.dev.clone(),
            vec!["new".into()],
            url.clone(),
            vec!["new/sub/keep.txt".into()]
        )
        .await
        .is_err());
        fs::write(f.root().join("text.txt"), "must-survive").unwrap();
        let preview = crate::discard::preview(&f.dev, &["text.txt".into()], &url)
            .await
            .unwrap();
        let blocked_data = f.temp.join("not-a-directory");
        fs::write(&blocked_data, "unavailable backup storage").unwrap();
        let old_backup = f.temp.join("data/recovery/discard-existing/0");
        fs::create_dir_all(old_backup.parent().unwrap()).unwrap();
        fs::write(&old_backup, "existing backup must remain unchanged").unwrap();
        let outcome = crate::discard::execute_workspace_discard(preview.id)
            .await
            .unwrap();
        assert!(outcome.error.is_none(), "{:?}", outcome.error);
        assert_eq!(
            fs::read_to_string(f.root().join("text.txt")).unwrap(),
            "base\n"
        );
        assert_eq!(
            fs::read_to_string(blocked_data).unwrap(),
            "unavailable backup storage"
        );
        assert_eq!(
            fs::read_to_string(old_backup).unwrap(),
            "existing backup must remain unchanged"
        );
        assert_eq!(
            fs::read_dir(f.temp.join("data/recovery")).unwrap().count(),
            1
        );
    });
}

#[test]
fn discard_status_from_a_subdirectory_maps_paths_and_leaves_unrelated_trees_unqueried() {
    let f = Fixture::new();
    f.seed_directory();
    runtime().block_on(async {
        fs::write(f.root().join("folder/a.txt"), "changed").unwrap();
        fs::write(f.root().join("folder/hidden.txt"), "keep-hidden").unwrap();
        fs::create_dir(f.root().join("unrelated")).unwrap();
        for index in 0..128 {
            fs::write(f.root().join(format!("unrelated/{index}.txt")), "untouched").unwrap();
        }
        let sub = f.root().join("folder").to_string_lossy().into_owned();
        let url = format!("{}/dev/folder", f.url);
        let preview = crate::discard::preview(&sub, &["a.txt".into()], &url)
            .await
            .unwrap();
        let outcome = crate::discard::execute(&preview.id).await.unwrap();
        assert!(outcome.error.is_none());
        let patch = outcome.status.unwrap();
        assert_eq!(patch.workspace, sub);
        assert_eq!(patch.expected_url, url);
        assert_eq!(patch.paths, [".", "a.txt"]);
        assert!(patch.subtrees.is_empty());
        assert!(patch.entries.is_empty());
        let full = w::local_status(&sub, false).await.unwrap();
        assert_eq!(full.len(), 1);
        assert_eq!(full[0].path, "hidden.txt");
        assert_eq!(
            fs::read_dir(f.root().join("unrelated")).unwrap().count(),
            128
        );
    });
}

#[test]
fn discard_modified_files_reports_scoped_command_cost() {
    let f = Fixture::new();
    let files: Vec<_> = (0..24).map(|i| format!("file-{i:02}.txt")).collect();
    for file in &files {
        fs::write(f.root().join(file), "base").unwrap();
    }
    let mut add = vec!["add", "--"];
    add.extend(files.iter().map(String::as_str));
    f.svn(Some(&f.dev), &add);
    f.svn(Some(&f.dev), &["commit", "-m", "discard benchmark fixture"]);
    for file in &files {
        fs::write(f.root().join(file), "local edit").unwrap();
    }
    f.svn(
        Some(&f.dev),
        &["propset", "discard-property", "local", &files[0]],
    );
    fs::write(f.root().join("text.txt"), "keep unselected").unwrap();
    runtime().block_on(async {
        crate::svn::capture_commands(&f.dev);
        let started = std::time::Instant::now();
        let preview = crate::discard::preview(&f.dev, &files, &format!("{}/dev", f.url))
            .await
            .unwrap();
        let preview_ms = started.elapsed().as_secs_f64() * 1000.;
        let preview_commands = crate::svn::take_commands(&f.dev);
        crate::svn::capture_commands(&f.dev);
        let started = std::time::Instant::now();
        let result = crate::discard::execute(&preview.id).await.unwrap();
        let execute_ms = started.elapsed().as_secs_f64() * 1000.;
        let execute_commands = crate::svn::take_commands(&f.dev);
        eprintln!(
            "DISCARD24 preview_ms={preview_ms:.1} preview_commands={} execute_ms={execute_ms:.1} execute_commands={}",
            preview_commands.len(),
            execute_commands.len(),
        );
        assert!(preview_commands.len() <= 4, "{preview_commands:?}");
        assert!(execute_commands.len() <= 7, "{execute_commands:?}");
        assert_eq!(
            execute_commands.iter().filter(|args| args[0] == "revert").count(),
            1,
        );
        assert!(result.error.is_none(), "{:?}", result.error);
        assert_eq!(result.completed_paths, files);
        assert!(result.status.unwrap().entries.is_empty());
        for file in &files {
            assert_eq!(fs::read(f.root().join(file)).unwrap(), b"base");
        }
        assert_eq!(fs::read(f.root().join("text.txt")).unwrap(), b"keep unselected");
        assert_eq!(f.svn(Some(&f.dev), &["status", "--", &files[0]]), "");
    });
}

#[cfg(windows)]
#[test]
fn discard_batch_reports_a_locked_tracked_path_as_retained() {
    use std::os::windows::fs::OpenOptionsExt;
    let f = Fixture::new();
    let locked = "locked@&.txt";
    fs::write(f.root().join(locked), "base locked").unwrap();
    f.svn(Some(&f.dev), &["add", "--", &w::target(locked)]);
    f.svn(Some(&f.dev), &["commit", "-m", "seed locked tracked file"]);
    fs::write(f.root().join(locked), "keep while locked").unwrap();
    fs::write(f.root().join("asset.uasset"), [0, 71, 255]).unwrap();
    let files = vec![locked.into(), "asset.uasset".into()];
    runtime().block_on(async {
        let plan = crate::discard::preview(&f.dev, &files, &format!("{}/dev", f.url))
            .await
            .unwrap();
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(f.root().join(locked))
            .unwrap();
        let outcome = crate::discard::execute(&plan.id).await.unwrap();
        assert!(outcome.error.is_some());
        assert_eq!(outcome.completed_paths, ["asset.uasset"]);
        let patch = outcome.status.unwrap();
        assert_eq!(patch.entries.len(), 1);
        assert_eq!(patch.entries[0].path, locked);
        assert_eq!(
            fs::read(f.root().join(locked)).unwrap(),
            b"keep while locked"
        );
        drop(lock);
        // SVN can leave an interrupted filesystem work item in its queue
        // after a Windows sharing violation. Cleanup may finish that revert.
        f.svn(Some(&f.dev), &["cleanup"]);
        if fs::read(f.root().join(locked)).unwrap() != b"base locked" {
            let retry =
                crate::discard::preview(&f.dev, &[locked.into()], &format!("{}/dev", f.url))
                    .await
                    .unwrap();
            let outcome = crate::discard::execute(&retry.id).await.unwrap();
            assert!(outcome.error.is_none(), "{:?}", outcome.error);
            assert_eq!(outcome.completed_paths, [locked]);
        }
        assert_eq!(fs::read(f.root().join(locked)).unwrap(), b"base locked");
    });
}

#[test]
#[ignore = "explicit synthetic performance measurement; never opens a user workspace"]
fn benchmark_discard_refresh_in_synthetic_repository() {
    let f = Fixture::new();
    fs::create_dir(f.root().join("unrelated")).unwrap();
    for index in 0..10_000 {
        fs::write(f.root().join(format!("unrelated/{index}.txt")), "synthetic").unwrap();
    }
    f.svn(Some(&f.dev), &["add", "unrelated"]);
    f.svn(
        Some(&f.dev),
        &["commit", "-m", "synthetic performance dataset"],
    );
    f.svn(Some(&f.dev), &["update"]);
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_test_writer()
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        runtime().block_on(async {
        // Warm filesystem caches; these are native query timings, not WebView
        // interaction timings. Scope refresh always precedes the full scan.
        crate::svn::cached_status(&f.dev, true, None).await.unwrap();
        for round in 0..3 {
            fs::write(f.root().join("text.txt"), format!("changed-{round}")).unwrap();
            let preview = crate::discard::preview(&f.dev, &["text.txt".into()], &format!("{}/dev", f.url)).await.unwrap();
            let outcome = crate::discard::execute(&preview.id).await.unwrap();
            assert!(outcome.error.is_none());
            let patch = outcome.status.unwrap();
            assert_eq!(patch.paths, [".", "text.txt"]);
            assert!(patch.subtrees.is_empty());
            let start = std::time::Instant::now();
            let status_path = f.dev.clone();
            let info_path = f.dev.clone();
            let full_task = tokio::spawn(async move { crate::svn::cached_status(&status_path, true, None).await });
            let info_task = tokio::spawn(async move { crate::svn::info(&info_path).await });
            crate::svn::local_revision(&f.dev).await.unwrap();
            let full = full_task.await.unwrap().unwrap();
            info_task.await.unwrap().unwrap();
            println!("SYNTHETIC_DISCARD_REFRESH round={round} unrelated_files=10000 full_refresh_ms={}", start.elapsed().as_millis());
            assert!(full.is_empty());
        }
    })
    });
}

#[test]
fn discard_new_unversioned_contents_after_preview_and_subdirectory_property_scope() {
    let f = Fixture::new();
    f.seed_directory();
    runtime().block_on(async {
        let url = format!("{}/dev", f.url);
        fs::create_dir(f.root().join("new")).unwrap();
        fs::write(f.root().join("new/one.txt"), "first").unwrap();
        let preview = crate::discard::preview(&f.dev, &["new".into()], &url)
            .await
            .unwrap();
        fs::write(f.root().join("new/two.txt"), "late-content").unwrap();
        assert!(crate::discard::execute(&preview.id).await.is_err());
        assert_eq!(
            fs::read_to_string(f.root().join("new/one.txt")).unwrap(),
            "first"
        );
        assert_eq!(
            fs::read_to_string(f.root().join("new/two.txt")).unwrap(),
            "late-content"
        );
        f.svn(
            Some(&f.dev),
            &["propset", "custom", "sub-property", "folder"],
        );
        fs::write(f.root().join("folder/a.txt"), "keep-child").unwrap();
        f.svn(Some(&f.dev), &["propset", "custom", "root-property", "."]);
        let child_preview = crate::discard::preview_workspace_discard(
            f.dev.clone(),
            vec!["folder/a.txt".into()],
            url.clone(),
            vec![".".into(), "folder".into()],
        )
        .await
        .unwrap();
        assert!(crate::discard::execute(&child_preview.id)
            .await
            .unwrap()
            .error
            .is_none());
        assert!(f
            .svn(Some(&f.dev), &["propget", "custom", "."])
            .contains("root-property"));
        assert!(f
            .svn(Some(&f.dev), &["propget", "custom", "folder"])
            .contains("sub-property"));
        fs::write(f.root().join("folder/a.txt"), "keep-child").unwrap();
        let sub = f.root().join("folder").to_string_lossy().into_owned();
        let preview = crate::discard::preview(&sub, &[".".into()], &format!("{url}/folder"))
            .await
            .unwrap();
        assert_eq!(preview.nodes[0].path, "folder");
        assert!(crate::discard::execute(&preview.id)
            .await
            .unwrap()
            .error
            .is_none());
        assert_eq!(
            fs::read_to_string(f.root().join("folder/a.txt")).unwrap(),
            "keep-child"
        );
    });
}

#[test]
fn discard_status_scope_avoids_unrelated_subtrees_but_expands_structural_targets() {
    let f = Fixture::new();
    f.seed_directory();
    runtime().block_on(async {
        fs::write(f.root().join("text.txt"), "selected").unwrap();
        fs::write(f.root().join("folder/a.txt"), "unselected").unwrap();
        let identity = w::identity(&f.dev).await.unwrap();
        let statuses = crate::discard::selection_status(&identity, &["text.txt".into()])
            .await
            .unwrap();
        assert!(statuses
            .iter()
            .any(|s| s.path == "text.txt" && s.status_code == "modified"));
        assert!(statuses
            .iter()
            .all(|s| s.path == "." || s.path == "text.txt"));
        f.svn(Some(&f.dev), &["delete", "--force", "folder"]);
        let statuses = crate::discard::selection_status(&identity, &["folder".into()])
            .await
            .unwrap();
        for child in [
            "folder",
            "folder/a.txt",
            "folder/b.uasset",
            "folder/hidden.txt",
        ] {
            assert!(statuses
                .iter()
                .any(|s| s.path == child && s.status_code == "deleted"));
        }
        assert!(!statuses.iter().any(|s| s.path == "text.txt"));
    });
}

#[test]
fn keeping_current_binary_conflict_result_preserves_edits_and_backup_bytes() {
    let f = Fixture::new();
    fs::write(f.root().join("asset.uasset"), [0, 14, 24]).unwrap();
    f.svn(Some(&f.dev), &["commit", "-m", "synthetic incoming binary"]);
    fs::write(PathBuf::from(&f.publish).join("asset.uasset"), [0, 34, 44]).unwrap();
    f.svn(
        Some(&f.publish),
        &["commit", "-m", "synthetic local binary"],
    );
    f.svn(Some(&f.publish), &["update"]);
    runtime().block_on(async {
        let data = f.temp.join("data");
        let plan = w::repository_preview(f.publish.clone(), format!("{}/dev", f.url), Some(4))
            .await
            .unwrap();
        let merged = w::execute_plan(&data, &plan.id).await.unwrap();
        assert_eq!(merged.conflicts, ["asset.uasset"]);
        // Simulate additional edits after the conflict, such as a local rebuild.
        let working = PathBuf::from(&f.publish).join("asset.uasset");
        let desired = [0, 97, 98, 255, 99];
        fs::write(&working, desired).unwrap();
        let before = stash::hash_file(&working).unwrap();
        let result = w::resolve(
            &data,
            &f.publish,
            "asset.uasset",
            "working",
            &format!("{}/publish", f.url),
        )
        .await
        .unwrap();
        assert!(result.error.is_none(), "{result:?}");
        assert!(result.conflicts.is_empty());
        assert_eq!(fs::read(&working).unwrap(), desired);
        assert_eq!(stash::hash_file(&working).unwrap(), before);
        let recoveries = fs::read_dir(data.join("recovery")).unwrap();
        let mut found = false;
        for recovery in recoveries {
            let path = recovery.unwrap().path();
            if path.join("working-file").exists() {
                assert_eq!(fs::read(path.join("working-file")).unwrap(), desired);
                let manifest: serde_json::Value =
                    serde_json::from_slice(&fs::read(path.join("manifest.json")).unwrap()).unwrap();
                assert_eq!(manifest["strategy"], "working");
                assert!(!manifest["artifacts"].as_array().unwrap().is_empty());
                for artifact in manifest["artifacts"].as_array().unwrap() {
                    assert_eq!(
                        stash::hash_file(&path.join(artifact["backup"].as_str().unwrap())).unwrap(),
                        artifact["hash"].as_str().unwrap()
                    );
                }
                found = true;
            }
        }
        assert!(found, "resolution backup was not retained");
    });
}

#[test]
fn scoped_submission_patches_only_selected_paths_and_avoids_recursive_status() {
    let f = Fixture::new();
    f.seed_directory();
    fs::write(f.root().join("folder/a.txt"), "selected change").unwrap();
    fs::write(f.root().join("asset.uasset"), [0, 19, 255]).unwrap();
    f.svn(Some(&f.dev), &["propset", "synthetic-prop", "keep", "."]);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    crate::svn::capture_commands(&f.dev);
    let result = runtime
        .block_on(crate::svn::commit_selection(
            &f.dev,
            "selected only",
            &["folder/a.txt".into()],
            Some(&format!("{}/dev", f.url)),
            false,
        ))
        .unwrap();
    let commands = crate::svn::take_commands(&f.dev);
    assert!(result.success, "{result:?}");
    let patch = result.status.unwrap();
    assert!(patch.subtrees.is_empty());
    assert!(patch.paths.contains(&"folder/a.txt".into()));
    assert!(patch
        .entries
        .iter()
        .any(|s| s.path == "." && s.prop_status == "modified"));
    assert!(!patch.entries.iter().any(|s| s.path == "asset.uasset"));
    let statuses: Vec<_> = commands.iter().filter(|a| a[0] == "status").collect();
    assert_eq!(
        statuses.len(),
        2,
        "one validation and one scoped patch: {commands:?}"
    );
    for args in statuses {
        assert!(args.windows(2).any(|a| a == ["--depth", "empty"]));
        let targets = &args[args.iter().position(|a| a == "--").unwrap() + 1..];
        assert!(
            targets
                .iter()
                .all(|p| [".", "folder@", "folder/a.txt@"].contains(&p.as_str())),
            "{targets:?}"
        );
    }
    let remaining = f.svn(Some(&f.dev), &["status"]);
    assert!(remaining.contains("asset.uasset"));
    assert!(!remaining.contains("a.txt"));
    assert_eq!(
        fs::read(f.root().join("asset.uasset")).unwrap(),
        [0, 19, 255]
    );
}

#[test]
fn scoped_submission_adds_then_requires_explicit_review_and_retains_unselected_children() {
    let f = Fixture::new();
    f.seed_directory();
    fs::create_dir(f.root().join("new-folder")).unwrap();
    fs::write(f.root().join("new-folder/new.txt"), "new").unwrap();
    fs::write(f.root().join("folder/a.txt"), "keep unselected").unwrap();
    f.svn(
        Some(&f.dev),
        &[
            "propset",
            "synthetic-prop",
            "selected directory property",
            "folder",
        ],
    );
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let head = f.svn(None, &["info", "--show-item", "revision", &f.url]);
    let first = runtime
        .block_on(crate::svn::commit_selection(
            &f.dev,
            "add only",
            &["new-folder".into(), "folder".into()],
            None,
            false,
        ))
        .unwrap();
    assert!(first.success && first.added, "{first:?}");
    assert_eq!(first.added_paths, ["new-folder"]);
    assert_eq!(
        f.svn(None, &["info", "--show-item", "revision", &f.url]),
        head
    );
    assert!(first
        .status
        .unwrap()
        .entries
        .iter()
        .any(|s| s.path == "new-folder/new.txt" && s.status_code == "added"));
    let second = runtime
        .block_on(crate::svn::commit_selection(
            &f.dev,
            "reviewed addition",
            &[
                "new-folder".into(),
                "new-folder/new.txt".into(),
                "folder".into(),
            ],
            None,
            false,
        ))
        .unwrap();
    assert!(second.success && !second.added, "{second:?}");
    assert!(
        f.svn(Some(&f.dev), &["status"]).contains("folder\\a.txt")
            || f.svn(Some(&f.dev), &["status"]).contains("folder/a.txt")
    );
}

#[test]
fn scoped_submission_keeps_atomic_directory_guards_for_deleted_missing_replaced_and_copied() {
    let f = Fixture::new();
    f.seed_directory();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let attempt = |files: &[String], auto| {
        runtime.block_on(crate::svn::commit_selection(
            &f.dev,
            "directory scope",
            files,
            None,
            auto,
        ))
    };
    fs::remove_dir_all(f.root().join("folder")).unwrap();
    let partial = attempt(&["folder".into()], true).unwrap();
    assert!(
        !partial.success,
        "must reject an implicit recursive missing deletion: {partial:?}"
    );
    assert!(!f.root().join("folder").exists());
    assert!(f.svn(Some(&f.dev), &["status"]).contains('!'));
    f.svn(Some(&f.dev), &["revert", "-R", "folder"]);
    f.svn(Some(&f.dev), &["delete", "folder"]);
    assert!(!attempt(&["folder".into()], false).unwrap().success);
    f.svn(Some(&f.dev), &["revert", "-R", "folder"]);
    f.svn(Some(&f.dev), &["delete", "folder"]);
    fs::create_dir(f.root().join("folder")).unwrap();
    fs::write(f.root().join("folder/new.txt"), "replacement").unwrap();
    f.svn(Some(&f.dev), &["add", "folder"]);
    assert!(
        !attempt(&["folder".into(), "folder/new.txt".into()], false)
            .unwrap()
            .success
    );
    f.svn(Some(&f.dev), &["revert", "-R", "folder"]);
    // Revert can leave unversioned replacement files; the next copy is separate.
    f.svn(Some(&f.dev), &["copy", "folder", "copy-folder"]);
    assert!(!attempt(&["copy-folder".into()], false).unwrap().success);
    f.svn(Some(&f.dev), &["revert", "-R", "copy-folder"]);
    fs::remove_dir_all(f.root().join("folder")).unwrap();
    let complete: Vec<String> = [
        "folder",
        "folder/a.txt",
        "folder/b.uasset",
        "folder/hidden.txt",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    let result = attempt(&complete, true).unwrap();
    assert!(result.success, "{result:?}");
    assert!(
        result.status.is_some(),
        "directory removal must return a usable patch: {result:?}"
    );
    assert!(!f
        .svn(None, &["list", &format!("{}/dev", f.url)])
        .contains("folder/"));
}

#[test]
fn scoped_submission_deletes_only_selected_missing_files_and_rejects_source_changes() {
    let f = Fixture::new();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    fs::remove_file(f.root().join("delete.txt")).unwrap();
    fs::remove_file(f.root().join("asset.uasset")).unwrap();
    let result = runtime
        .block_on(crate::svn::commit_selection(
            &f.dev,
            "selected missing",
            &["delete.txt".into()],
            None,
            true,
        ))
        .unwrap();
    assert!(result.success, "{result:?}");
    assert!(result.status.is_some(), "{result:?}");
    assert!(f.svn(Some(&f.dev), &["status"]).contains("asset.uasset"));
    fs::write(f.root().join("text.txt"), "local").unwrap();
    let before = serde_json::to_value(
        crate::svn::parse_status_xml(&f.svn(Some(&f.dev), &["status", "--xml"])).unwrap(),
    )
    .unwrap();
    assert!(runtime
        .block_on(crate::svn::commit_selection(
            &f.dev,
            "wrong branch",
            &["text.txt".into()],
            Some(&format!("{}/publish", f.url)),
            false
        ))
        .is_err());
    assert_eq!(
        serde_json::to_value(
            crate::svn::parse_status_xml(&f.svn(Some(&f.dev), &["status", "--xml"])).unwrap()
        )
        .unwrap(),
        before
    );
}

#[test]
fn scoped_submission_rejects_file_externals_and_conflicts_without_writes() {
    let f = Fixture::new();
    f.svn(
        Some(&f.dev),
        &[
            "propset",
            "svn:externals",
            "^/publish/text.txt external.txt",
            ".",
        ],
    );
    f.svn(Some(&f.dev), &["update"]);
    fs::write(f.root().join("external.txt"), "external edit").unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let before = serde_json::to_value(
        crate::svn::parse_status_xml(&f.svn(Some(&f.dev), &["status", "--xml"])).unwrap(),
    )
    .unwrap();
    let result = runtime.block_on(crate::svn::commit_selection(
        &f.dev,
        "external",
        &["external.txt".into()],
        None,
        false,
    ));
    assert!(result.is_err(), "{result:?}");
    assert_eq!(
        serde_json::to_value(
            crate::svn::parse_status_xml(&f.svn(Some(&f.dev), &["status", "--xml"])).unwrap()
        )
        .unwrap(),
        before
    );
    let observer = f
        .temp
        .join("conflict-observer")
        .to_string_lossy()
        .into_owned();
    f.svn(None, &["checkout", &format!("{}/dev", f.url), &observer]);
    fs::write(PathBuf::from(&observer).join("text.txt"), "remote text").unwrap();
    fs::write(PathBuf::from(&observer).join("asset.uasset"), [0, 88, 255]).unwrap();
    f.svn(Some(&observer), &["commit", "-m", "conflicting change"]);
    fs::write(f.root().join("text.txt"), "local text").unwrap();
    fs::write(f.root().join("asset.uasset"), [0, 99, 255]).unwrap();
    f.svn(Some(&f.dev), &["update"]);
    for file in ["text.txt", "asset.uasset"] {
        let bytes = fs::read(f.root().join(file)).unwrap();
        let before = serde_json::to_value(
            crate::svn::parse_status_xml(&f.svn(Some(&f.dev), &["status", "--xml"])).unwrap(),
        )
        .unwrap();
        assert!(runtime
            .block_on(crate::svn::commit_selection(
                &f.dev,
                "conflict",
                &[file.into()],
                None,
                false
            ))
            .is_err());
        assert_eq!(fs::read(f.root().join(file)).unwrap(), bytes);
        assert_eq!(
            serde_json::to_value(
                crate::svn::parse_status_xml(&f.svn(Some(&f.dev), &["status", "--xml"])).unwrap()
            )
            .unwrap(),
            before
        );
    }
}

#[test]
#[ignore = "explicit local synthetic submission benchmark; never opens a user workspace"]
fn benchmark_scoped_submission() {
    use std::time::Instant;
    let runtime = tokio::runtime::Runtime::new().unwrap();
    for (tracked, untracked) in [(500, 500), (4000, 8000)] {
        let f = Fixture::new();
        fs::create_dir(f.root().join("tracked")).unwrap();
        for i in 0..tracked {
            fs::write(
                f.root().join(format!("tracked/file-{i}.txt")),
                vec![b'a'; 1024],
            )
            .unwrap();
        }
        f.svn(Some(&f.dev), &["add", "tracked"]);
        f.svn(Some(&f.dev), &["commit", "-m", "synthetic benchmark seed"]);
        fs::create_dir(f.root().join("untracked")).unwrap();
        for i in 0..untracked {
            fs::write(
                f.root().join(format!("untracked/file-{i}.txt")),
                b"untracked",
            )
            .unwrap();
        }
        let mut direct = Vec::new();
        let mut legacy = Vec::new();
        let mut scoped = Vec::new();
        for round in 0..3 {
            for strategy in ["direct", "legacy", "scoped"] {
                fs::write(
                    f.root().join("tracked/file-0.txt"),
                    format!("{round}-{strategy}-{}", "x".repeat(1024)),
                )
                .unwrap();
                let started = Instant::now();
                match strategy {
                    "direct" => {
                        f.svn(
                            Some(&f.dev),
                            &[
                                "commit",
                                "--depth",
                                "empty",
                                "-m",
                                "direct",
                                "--",
                                "tracked/file-0.txt",
                            ],
                        );
                        direct.push(started.elapsed().as_secs_f64() * 1000.);
                    }
                    "legacy" => {
                        runtime.block_on(async {
                            // Reproduce the old foreground sequence: front-end
                            // full status/inventory, backend full status, commit,
                            // and a forced full post-mutation status/inventory.
                            crate::svn::cached_status(&f.dev, true, None).await.unwrap();
                            let writer = w::acquire(&f.dev).await.unwrap();
                            crate::svn::status(&f.dev).await.unwrap();
                            crate::svn::execute_svn(
                                &[
                                    "commit",
                                    "--depth",
                                    "empty",
                                    "-m",
                                    "legacy",
                                    "--",
                                    "tracked/file-0.txt",
                                ],
                                Some(&f.dev),
                            )
                            .await
                            .unwrap();
                            drop(writer);
                            crate::svn::invalidate_status(&f.root()).unwrap();
                            let revision_path = f.dev.clone();
                            let revision = tokio::spawn(async move {
                                crate::svn::local_revision(&revision_path).await
                            });
                            let info_path = f.dev.clone();
                            let info =
                                tokio::spawn(async move { crate::svn::info(&info_path).await });
                            crate::svn::cached_status(&f.dev, true, None).await.unwrap();
                            revision.await.unwrap().unwrap();
                            info.await.unwrap().unwrap();
                        });
                        legacy.push(started.elapsed().as_secs_f64() * 1000.);
                    }
                    _ => {
                        let result = runtime
                            .block_on(crate::svn::commit_selection(
                                &f.dev,
                                "scoped",
                                &["tracked/file-0.txt".into()],
                                Some(&format!("{}/dev", f.url)),
                                false,
                            ))
                            .unwrap();
                        assert!(result.success && result.status.is_some(), "{result:?}");
                        scoped.push(started.elapsed().as_secs_f64() * 1000.);
                        println!("PHASE tracked={tracked} round={round} checkMs={:.3} commitMs={:.3} refreshMs={:.3}", result.timings.check_ms, result.timings.commit_ms, result.timings.refresh_ms);
                    }
                }
            }
        }
        let median = |values: &mut Vec<f64>| {
            values.sort_by(f64::total_cmp);
            values[1]
        };
        println!("SYNTHETIC_SUBMISSION tracked={tracked} untracked={untracked} directMedianMs={:.3} legacyMedianMs={:.3} scopedMedianMs={:.3}", median(&mut direct), median(&mut legacy), median(&mut scoped));
    }
}

#[test]
#[cfg(windows)]
fn scoped_submission_failed_hook_restores_missing_and_post_commit_edits_remain_visible() {
    let f = Fixture::new();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let hooks = f.temp.join("repository/hooks");
    let pre = hooks.join("pre-commit.bat");
    fs::write(&pre, "@echo off\r\nexit /b 1\r\n").unwrap();
    fs::remove_file(f.root().join("delete.txt")).unwrap();
    let head = f.svn(None, &["info", "--show-item", "revision", &f.url]);
    let rejected = runtime
        .block_on(crate::svn::commit_selection(
            &f.dev,
            "rejected",
            &["delete.txt".into()],
            None,
            true,
        ))
        .unwrap();
    assert!(!rejected.success, "{rejected:?}");
    assert!(!f.root().join("delete.txt").exists());
    assert!(rejected
        .status
        .unwrap()
        .entries
        .iter()
        .any(|s| s.path == "delete.txt" && s.status_code == "missing"));
    assert_eq!(
        f.svn(None, &["info", "--show-item", "revision", &f.url]),
        head
    );
    fs::remove_file(pre).unwrap();
    // An editor can save immediately after SVN exits, before the local patch.
    // Inject at that boundary: a server hook runs before client bookkeeping and
    // is not a reliable simulation of a post-command filesystem edit.
    let edited = f.root().join("text.txt");
    crate::svn::after_test_commit(&f.dev, move || {
        fs::write(edited, "edited while committing").unwrap();
    });
    fs::write(f.root().join("text.txt"), "submitted text").unwrap();
    let accepted = runtime
        .block_on(crate::svn::commit_selection(
            &f.dev,
            "with late edit",
            &["text.txt".into()],
            None,
            false,
        ))
        .unwrap();
    assert!(accepted.success, "{accepted:?}");
    assert!(accepted
        .status
        .unwrap()
        .entries
        .iter()
        .any(|s| s.path == "text.txt" && s.status_code == "modified"));
    assert!(fs::read_to_string(f.root().join("text.txt"))
        .unwrap()
        .contains("edited while committing"));
    assert_eq!(
        f.svn(None, &["cat", &format!("{}/dev/text.txt", f.url)]),
        "submitted text"
    );
}

#[test]
fn scoped_submission_cancelled_missing_addition_does_not_create_an_unrelated_commit() {
    let f = Fixture::new();
    fs::write(f.root().join("new.txt"), "new file").unwrap();
    f.svn(Some(&f.dev), &["add", "new.txt"]);
    fs::remove_file(f.root().join("new.txt")).unwrap();
    fs::write(f.root().join("text.txt"), "keep local").unwrap();
    let head = f.svn(None, &["info", "--show-item", "revision", &f.url]);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let outcome = runtime
        .block_on(crate::svn::commit_selection(
            &f.dev,
            "cancel addition",
            &["new.txt".into()],
            None,
            true,
        ))
        .unwrap();
    assert!(outcome.success && outcome.status.is_some(), "{outcome:?}");
    assert_eq!(
        f.svn(None, &["info", "--show-item", "revision", &f.url]),
        head
    );
    assert!(f.svn(Some(&f.dev), &["status"]).contains("text.txt"));
    assert!(!f.root().join("new.txt").exists());
}

#[test]
fn native_update_returns_before_status_inventory_and_preserves_local_asset_edits() {
    let f = Fixture::new();
    let observer = f
        .temp
        .join("update-producer")
        .to_string_lossy()
        .into_owned();
    f.svn(None, &["checkout", &format!("{}/dev", f.url), &observer]);
    fs::write(PathBuf::from(&observer).join("text.txt"), "incoming text").unwrap();
    f.svn(Some(&observer), &["commit", "-m", "incoming update"]);
    fs::write(f.root().join("asset.uasset"), [0, 99, 255]).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    crate::svn::capture_commands(&f.dev);
    let result = runtime
        .block_on(crate::svn_update(f.dev.clone(), None, None, None))
        .unwrap();
    let commands = crate::svn::take_commands(&f.dev);
    assert!(result.success && result.conflicts.is_empty(), "{result:?}");
    assert_eq!(
        commands.len(),
        2,
        "only identity and native update belong to the foreground: {commands:?}"
    );
    assert!(commands.iter().any(|a| a[0] == "info"));
    assert!(commands.iter().any(|a| a[0] == "update"));
    assert!(!commands
        .iter()
        .any(|a| a[0] == "status" || a[0] == "list" || a[0] == "log"));
    assert_eq!(
        fs::read_to_string(f.root().join("text.txt")).unwrap(),
        "incoming text"
    );
    assert_eq!(
        fs::read(f.root().join("asset.uasset")).unwrap(),
        [0, 99, 255]
    );
    let status = runtime.block_on(crate::svn::status(&f.dev)).unwrap();
    assert!(status
        .iter()
        .any(|s| s.path == "asset.uasset" && s.status_code == "modified"));
}

#[test]
fn native_update_reports_text_and_binary_conflicts_without_a_foreground_status_scan() {
    let f = Fixture::new();
    let observer = f
        .temp
        .join("update-conflict-producer")
        .to_string_lossy()
        .into_owned();
    f.svn(None, &["checkout", &format!("{}/dev", f.url), &observer]);
    fs::write(PathBuf::from(&observer).join("text.txt"), "incoming text").unwrap();
    fs::write(PathBuf::from(&observer).join("asset.uasset"), [0, 77, 255]).unwrap();
    f.svn(Some(&observer), &["commit", "-m", "incoming conflict"]);
    fs::write(f.root().join("text.txt"), "local text").unwrap();
    fs::write(f.root().join("asset.uasset"), [0, 99, 255]).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    crate::svn::capture_commands(&f.dev);
    let result = runtime
        .block_on(crate::svn_update(f.dev.clone(), None, None, None))
        .unwrap();
    let commands = crate::svn::take_commands(&f.dev);
    assert!(result.success, "{result:?}");
    assert!(result.conflicts.contains(&"text.txt".into()));
    assert!(result.conflicts.contains(&"asset.uasset".into()));
    assert!(!commands.iter().any(|a| a[0] == "status"));
    assert_eq!(
        fs::read(f.root().join("asset.uasset")).unwrap(),
        [0, 99, 255]
    );
    assert!(f.svn(Some(&f.dev), &["status"]).contains('C'));
}

#[test]
#[ignore = "explicit synthetic update timing; never opens a user workspace or server"]
fn benchmark_native_update_completion() {
    use std::time::Instant;
    let runtime = tokio::runtime::Runtime::new().unwrap();
    for (tracked, untracked) in [(500, 500), (4000, 8000)] {
        let f = Fixture::new();
        fs::create_dir(f.root().join("tracked")).unwrap();
        for i in 0..tracked {
            fs::write(f.root().join(format!("tracked/{i}.txt")), vec![b'a'; 1024]).unwrap();
        }
        f.svn(Some(&f.dev), &["add", "tracked"]);
        f.svn(Some(&f.dev), &["commit", "-m", "update benchmark seed"]);
        fs::create_dir(f.root().join("untracked")).unwrap();
        for i in 0..untracked {
            fs::write(f.root().join(format!("untracked/{i}.txt")), "untracked").unwrap();
        }
        let mut direct = Vec::new();
        let mut old = Vec::new();
        let mut new = Vec::new();
        let mut verification = Vec::new();
        for _ in 0..3 {
            let start = Instant::now();
            f.svn(Some(&f.dev), &["update"]);
            direct.push(start.elapsed().as_secs_f64() * 1000.);
            let start = Instant::now();
            runtime.block_on(async {
                crate::svn_update(f.dev.clone(), None, None, None)
                    .await
                    .unwrap();
                let info_path = f.dev.clone();
                let metadata = tokio::spawn(async move { crate::svn::info(&info_path).await });
                let revision_path = f.dev.clone();
                let revision =
                    tokio::spawn(async move { crate::svn::local_revision(&revision_path).await });
                crate::svn::cached_status(&f.dev, true, None).await.unwrap();
                metadata.await.unwrap().unwrap();
                revision.await.unwrap().unwrap();
            });
            old.push(start.elapsed().as_secs_f64() * 1000.);
            let start = Instant::now();
            runtime
                .block_on(crate::svn_update(f.dev.clone(), None, None, None))
                .unwrap();
            new.push(start.elapsed().as_secs_f64() * 1000.);
            let start = Instant::now();
            runtime.block_on(crate::svn::status(&f.dev)).unwrap();
            verification.push(start.elapsed().as_secs_f64() * 1000.);
        }
        let median = |v: &mut Vec<f64>| {
            v.sort_by(f64::total_cmp);
            v[1]
        };
        println!("SYNTHETIC_UPDATE tracked={tracked} untracked={untracked} cliMedianMs={:.3} oldForegroundMedianMs={:.3} newForegroundMedianMs={:.3} backgroundStatusMedianMs={:.3}",median(&mut direct),median(&mut old),median(&mut new),median(&mut verification));
    }
}

#[test]
#[cfg(windows)]
fn native_update_failure_invalidates_cached_status_without_a_foreground_scan() {
    use std::os::windows::fs::OpenOptionsExt;
    let f = Fixture::new();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime
        .block_on(crate::svn::cached_status(&f.dev, true, None))
        .unwrap();
    let observer = f
        .temp
        .join("update-lock-producer")
        .to_string_lossy()
        .into_owned();
    f.svn(None, &["checkout", &format!("{}/dev", f.url), &observer]);
    fs::write(PathBuf::from(&observer).join("text.txt"), "incoming text").unwrap();
    fs::write(PathBuf::from(&observer).join("asset.uasset"), [0, 77, 255]).unwrap();
    f.svn(Some(&observer), &["commit", "-m", "locked update"]);
    let locked = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(f.root().join("text.txt"))
        .unwrap();
    crate::svn::capture_commands(&f.dev);
    let result = runtime.block_on(crate::svn_update(f.dev.clone(), None, None, None));
    let commands = crate::svn::take_commands(&f.dev);
    assert!(result.is_err(), "{result:?}");
    assert!(!commands.iter().any(|a| a[0] == "status"));
    drop(locked);
    crate::svn::capture_commands(&f.dev);
    runtime
        .block_on(crate::svn::cached_status(&f.dev, false, None))
        .unwrap();
    let commands = crate::svn::take_commands(&f.dev);
    assert!(
        commands.iter().any(|a| a[0] == "status"),
        "the invalidated baseline must not be reused: {commands:?}"
    );
}

#[test]
fn history_updates_one_file_or_folder_without_updating_siblings() {
    let f = Fixture::new();
    f.seed_directory();
    let root = f.root();
    let url = format!("{}/dev", f.url);
    let file = "file@name.uasset";
    fs::write(root.join(file), [1, 0, 255, 7]).unwrap();
    f.svn(Some(&f.dev), &["add", "--", &w::target(file)]);
    f.svn(Some(&f.dev), &["commit", "-m", "seed additional binary"]);
    f.svn(Some(&f.dev), &["update"]);
    let old_revision = f
        .svn(Some(&f.dev), &["info", "--show-item", "revision"])
        .trim()
        .parse::<u64>()
        .unwrap();
    fs::write(root.join(file), [2, 0, 255, 11]).unwrap();
    fs::write(root.join("folder/a.txt"), "new subtree contents").unwrap();
    fs::write(root.join("text.txt"), "new sibling version").unwrap();
    f.svn(
        Some(&f.dev),
        &["commit", "-m", "change selected items and sibling"],
    );
    f.svn(Some(&f.dev), &["update"]);
    let head = f.svn(Some(&f.dev), &["info", "--show-item", "revision"]);
    fs::write(root.join("text.txt"), "unsaved sibling edit").unwrap();
    let file_url = f.svn(
        Some(&f.dev),
        &["info", "--show-item", "url", &w::target(file)],
    );
    let scope = |target: &str, source: &str| crate::UpdateScope {
        target: target.into(),
        source: source.trim().into(),
    };
    let update =
        |scope| crate::svn_update_path(f.dev.clone(), old_revision, url.clone(), scope, None);

    runtime().block_on(async {
        assert!(update(scope(".", &url)).await.is_err());
        assert!(update(scope(file, &format!("{url}/text.txt")))
            .await
            .is_err());
        assert!(update(scope("../publish", &format!("{}/publish", f.url)))
            .await
            .is_err());
        assert_eq!(fs::read(root.join(file)).unwrap(), [2, 0, 255, 11]);

        crate::svn::capture_commands(&f.dev);
        let result = update(scope(file, &file_url)).await.unwrap();
        let commands = crate::svn::take_commands(&f.dev);
        assert_eq!(
            commands
                .iter()
                .map(|args| args[0].as_str())
                .collect::<Vec<_>>(),
            ["info", "info", "info", "update"],
            "verify the working-copy source under the writer lock and query the selected path once"
        );
        assert!(result.success);
        assert!(result.conflicts.is_empty());
        assert_eq!(fs::read(root.join(file)).unwrap(), [1, 0, 255, 7]);
        assert_eq!(
            fs::read(root.join("folder/a.txt")).unwrap(),
            b"new subtree contents"
        );
        assert_eq!(
            f.svn(
                Some(&f.dev),
                &["info", "--show-item", "revision", &w::target(file)]
            )
            .trim(),
            old_revision.to_string()
        );

        fs::write(
            root.join("folder/hidden.txt"),
            "preserve local modification in target folder",
        )
        .unwrap();
        let result = update(scope("folder", &format!("{url}/folder")))
            .await
            .unwrap();
        assert!(result.success);
        assert!(result.conflicts.is_empty());
        assert_eq!(fs::read(root.join("folder/a.txt")).unwrap(), b"original-a");
        let subdirectory = root.join("folder").to_string_lossy().into_owned();
        let subdirectory_url = format!("{url}/folder");
        assert!(
            crate::svn_update_path(
                subdirectory,
                old_revision,
                subdirectory_url.clone(),
                scope("a.txt", &format!("{subdirectory_url}/a.txt")),
                None,
            )
            .await
            .unwrap()
            .success
        );
        assert_eq!(
            fs::read(root.join("folder/hidden.txt")).unwrap(),
            b"preserve local modification in target folder"
        );
        assert_eq!(
            fs::read(root.join("text.txt")).unwrap(),
            b"unsaved sibling edit"
        );
        assert_eq!(
            f.svn(
                Some(&f.dev),
                &["info", "--show-item", "revision", "text.txt"]
            ),
            head
        );
        assert_eq!(
            w::remote(&f.dev, &url)
                .await
                .unwrap()
                .0
                .revision
                .to_string(),
            head.trim()
        );
    });
}

#[test]
fn history_menu_copy_checkout_and_revision_guards_use_only_synthetic_repositories() {
    let f = Fixture::new();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let source = format!("{}/dev", f.url);
    let revision = f
        .svn(Some(&f.dev), &["info", "--show-item", "revision"])
        .trim()
        .parse::<u64>()
        .unwrap();
    let dest = format!("{}/history-branch", f.url);
    let before = f.svn(Some(&f.dev), &["status"]);
    let output = rt
        .block_on(crate::history_actions::history_copy(
            f.dev.clone(),
            source.clone(),
            revision,
            dest.clone(),
            "create branch at chosen revision".into(),
            source.clone(),
        ))
        .unwrap();
    assert!(!output.is_empty());
    assert_eq!(f.svn(None, &["cat", &format!("{dest}/text.txt")]), "base\n");
    assert_eq!(f.svn(Some(&f.dev), &["status"]), before);
    assert_eq!(
        f.svn(Some(&f.dev), &["info", "--show-item", "url"]).trim(),
        source
    );
    let head = f.svn(None, &["info", "--show-item", "revision", &f.url]);
    assert!(rt
        .block_on(crate::history_actions::history_copy(
            f.dev.clone(),
            source.clone(),
            revision,
            dest.clone(),
            "must not nest".into(),
            source.clone()
        ))
        .is_err());
    assert_eq!(
        f.svn(None, &["info", "--show-item", "revision", &f.url]),
        head
    );
    assert!(!f.svn(None, &["list", &dest]).contains("dev/"));
    assert!(rt
        .block_on(crate::history_actions::history_copy(
            f.dev.clone(),
            source.clone(),
            revision,
            format!("{}/bad-source", f.url),
            "wrong context".into(),
            format!("{}/publish", f.url)
        ))
        .is_err());
    let checkout = f.temp.join("new checkout");
    rt.block_on(crate::history_actions::history_checkout(
        f.dev.clone(),
        source.clone(),
        revision,
        checkout.to_string_lossy().into_owned(),
        source.clone(),
    ))
    .unwrap();
    assert_eq!(
        fs::read(checkout.join("asset.uasset")).unwrap(),
        [0, 1, 255, 7]
    );
    assert!(rt
        .block_on(crate::history_actions::history_checkout(
            f.dev.clone(),
            source.clone(),
            revision,
            f.root().join("nested").to_string_lossy().into_owned(),
            source.clone()
        ))
        .is_err());
    assert!(rt
        .block_on(crate::history_actions::history_checkout(
            f.dev.clone(),
            source.clone(),
            revision,
            checkout.to_string_lossy().into_owned(),
            source.clone()
        ))
        .is_err());
    assert_eq!(
        fs::read(checkout.join("asset.uasset")).unwrap(),
        [0, 1, 255, 7]
    );
    assert!(rt
        .block_on(crate::svn_update(
            f.dev.clone(),
            Some(revision),
            Some(format!("{}/publish", f.url)),
            None,
        ))
        .is_err());
}

#[test]
fn history_menu_selected_merges_use_exact_sets_and_reverse_in_descending_order() {
    let f = Fixture::new();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let source = format!("{}/dev", f.url);
    let target = format!("{}/publish", f.url);
    let mut revs = Vec::new();
    for name in ["one.txt", "skip.txt", "two.txt"] {
        fs::write(f.root().join(name), name).unwrap();
        f.svn(Some(&f.dev), &["add", name]);
        f.svn(Some(&f.dev), &["commit", "-m", &format!("add {name}")]);
        revs.push(
            f.svn(None, &["info", "--show-item", "revision", &f.url])
                .trim()
                .parse::<u64>()
                .unwrap(),
        );
    }
    f.svn(Some(&f.publish), &["update"]);
    let plan = rt
        .block_on(w::repository_history_merge_preview(
            f.publish.clone(),
            source.clone(),
            vec![revs[2], revs[0], revs[0]],
            false,
            target,
        ))
        .unwrap();
    assert_eq!(plan.revisions, [revs[0], revs[2]]);
    assert!(
        !PathBuf::from(&f.publish).join("one.txt").exists(),
        "preview must not apply changes"
    );
    let outcome = rt
        .block_on(w::execute_plan(&f.temp.join("appdata"), &plan.id))
        .unwrap();
    assert!(outcome.error.is_none(), "{outcome:?}");
    assert!(PathBuf::from(&f.publish).join("one.txt").exists());
    assert!(PathBuf::from(&f.publish).join("two.txt").exists());
    assert!(!PathBuf::from(&f.publish).join("skip.txt").exists());
    f.svn(Some(&f.dev), &["update"]);
    let plan = rt
        .block_on(w::repository_history_merge_preview(
            f.dev.clone(),
            source.clone(),
            vec![revs[0], revs[2]],
            true,
            source.clone(),
        ))
        .unwrap();
    let head = f.svn(None, &["info", "--show-item", "revision", &f.url]);
    let outcome = rt
        .block_on(w::execute_plan(&f.temp.join("appdata"), &plan.id))
        .unwrap();
    assert!(outcome.error.is_none(), "{outcome:?}");
    assert!(!f.root().join("one.txt").exists());
    assert!(!f.root().join("two.txt").exists());
    assert!(f.root().join("skip.txt").exists());
    assert_eq!(
        f.svn(None, &["info", "--show-item", "revision", &f.url]),
        head,
        "reverse merge leaves changes uncommitted"
    );
}

#[test]
fn history_menu_stale_merge_preview_rejects_new_edits_and_preserves_assets() {
    let f = Fixture::new();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let source = format!("{}/dev", f.url);
    fs::write(f.root().join("text.txt"), "new remote text").unwrap();
    f.svn(Some(&f.dev), &["commit", "-m", "change"]);
    f.svn(Some(&f.dev), &["update"]);
    let revision = f
        .svn(Some(&f.dev), &["info", "--show-item", "revision"])
        .trim()
        .parse()
        .unwrap();
    let plan = rt
        .block_on(w::repository_history_merge_preview(
            f.dev.clone(),
            source.clone(),
            vec![revision],
            true,
            source,
        ))
        .unwrap();
    fs::write(f.root().join("asset.uasset"), [0, 99, 77]).unwrap();
    assert!(rt
        .block_on(w::execute_plan(&f.temp.join("appdata"), &plan.id))
        .is_err());
    assert_eq!(
        fs::read(f.root().join("asset.uasset")).unwrap(),
        [0, 99, 77]
    );
}

#[test]
fn history_menu_patch_export_is_per_revision_and_rejects_binary_or_existing_outputs() {
    let f = Fixture::new();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let source = format!("{}/dev", f.url);
    fs::write(f.root().join("text.txt"), "text patch\n").unwrap();
    f.svn(Some(&f.dev), &["commit", "-m", "text"]);
    let text_rev = f
        .svn(None, &["info", "--show-item", "revision", &f.url])
        .trim()
        .parse::<u64>()
        .unwrap();
    fs::write(f.root().join("asset.uasset"), [0, 99, 77]).unwrap();
    f.svn(Some(&f.dev), &["commit", "-m", "binary"]);
    let binary_rev = f
        .svn(None, &["info", "--show-item", "revision", &f.url])
        .trim()
        .parse::<u64>()
        .unwrap();
    let folder = f.temp.join("patches");
    fs::create_dir(&folder).unwrap();
    assert!(rt
        .block_on(crate::history_actions::history_export_patches(
            f.dev.clone(),
            source.clone(),
            vec![text_rev, binary_rev],
            folder.to_string_lossy().into_owned(),
            source.clone()
        ))
        .is_err());
    assert_eq!(
        fs::read_dir(&folder).unwrap().count(),
        0,
        "binary validation precedes every output write"
    );
    let files = rt
        .block_on(crate::history_actions::history_export_patches(
            f.dev.clone(),
            source.clone(),
            vec![text_rev],
            folder.to_string_lossy().into_owned(),
            source.clone(),
        ))
        .unwrap();
    assert_eq!(files.len(), 1);
    let bytes = fs::read(&files[0]).unwrap();
    assert!(String::from_utf8_lossy(&bytes).contains("+text patch"));
    assert!(rt
        .block_on(crate::history_actions::history_export_patches(
            f.dev.clone(),
            source.clone(),
            vec![text_rev],
            folder.to_string_lossy().into_owned(),
            source
        ))
        .is_err());
    assert_eq!(fs::read(&files[0]).unwrap(), bytes);
}

#[test]
#[cfg(windows)]
fn history_menu_log_message_respects_server_hooks_and_detects_stale_edits() {
    let f = Fixture::new();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let source = format!("{}/dev", f.url);
    let revision = 2;
    assert!(rt
        .block_on(crate::history_actions::history_edit_message(
            f.dev.clone(),
            source.clone(),
            revision,
            "initial".into(),
            "edited log".into(),
            source.clone()
        ))
        .is_err());
    fs::write(
        f.temp.join("repository/hooks/pre-revprop-change.bat"),
        "@echo off\r\nexit /b 0\r\n",
    )
    .unwrap();
    rt.block_on(crate::history_actions::history_edit_message(
        f.dev.clone(),
        source.clone(),
        revision,
        "initial".into(),
        "edited log\n\ndetails".into(),
        source.clone(),
    ))
    .unwrap();
    assert_eq!(
        f.svn(
            None,
            &[
                "propget",
                "--revprop",
                "--strict",
                "-r",
                "2",
                "svn:log",
                &f.url
            ]
        )
        .replace("\r\n", "\n"),
        "edited log\n\ndetails"
    );
    rt.block_on(crate::history_actions::history_edit_message(
        f.dev.clone(),
        source.clone(),
        revision,
        "edited log\n\ndetails".into(),
        "--force".into(),
        source.clone(),
    ))
    .unwrap();
    assert_eq!(
        f.svn(
            None,
            &[
                "propget",
                "--revprop",
                "--strict",
                "-r",
                "2",
                "svn:log",
                &f.url
            ]
        ),
        "--force"
    );
    assert!(rt
        .block_on(crate::history_actions::history_edit_message(
            f.dev.clone(),
            source.clone(),
            revision,
            "initial".into(),
            "stale overwrite".into(),
            source
        ))
        .is_err());
}

#[test]
fn history_menu_copy_follows_ancestry_and_refuses_cross_repository_sources() {
    let f = Fixture::new();
    let other = Fixture::new();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let current = format!("{}/dev", f.url);
    let copied = format!("{}/publish", f.url);
    let destination = format!("{}/from-ancestor", f.url);
    rt.block_on(crate::history_actions::history_copy(
        f.dev.clone(),
        copied,
        2,
        destination.clone(),
        "copy from a revision before publish existed".into(),
        current.clone(),
    ))
    .unwrap();
    assert_eq!(
        f.svn(None, &["cat", &format!("{destination}/text.txt")]),
        "base\n"
    );
    assert!(rt
        .block_on(crate::history_actions::history_copy(
            f.dev.clone(),
            format!("{}/dev", other.url),
            2,
            format!("{}/foreign", f.url),
            "refuse foreign repository".into(),
            current
        ))
        .is_err());
    assert!(!f.svn(None, &["list", &f.url]).contains("foreign/"));
}
