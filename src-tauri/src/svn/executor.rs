use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{OnceLock, RwLock};
use std::time::Duration;
use thiserror::Error;
use tokio::process::Command;

static SVN_EXECUTABLE: OnceLock<RwLock<PathBuf>> = OnceLock::new();

#[derive(Error, Debug)]
pub enum SvnError {
    #[error("SVN 命令执行失败：{0}")]
    CommandFailed(String),
    #[error("SVN 未安装或不在 PATH 中")]
    SvnNotFound,
    #[error("解析输出失败：{0}")]
    ParseError(String),
    #[error("无效的 SVN 参数：{0}")]
    InvalidArguments(String),
}

pub async fn execute_svn(args: &[&str], path: Option<&str>) -> Result<String, SvnError> {
    #[cfg(test)]
    if let Some(path) = path {
        let mut capture = TEST_COMMANDS.lock().unwrap();
        if let Some(commands) = capture.get_mut(&test_root_key(path)) {
            commands.push(args.iter().map(|s| s.to_string()).collect());
        }
    }
    let executable = current_svn_executable()?;
    let result = execute_svn_inner(executable, args, path).await;
    #[cfg(test)]
    if result.is_ok() && args.first() == Some(&"commit") {
        let action = path.and_then(|p| AFTER_TEST_COMMIT.lock().unwrap().remove(p));
        if let Some(action) = action {
            action();
        }
    }
    result
}

#[cfg(test)]
type TestAction = Box<dyn FnOnce() + Send>;
#[cfg(test)]
static AFTER_TEST_COMMIT: std::sync::Mutex<std::collections::BTreeMap<String, TestAction>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());
#[cfg(test)]
pub(crate) fn after_test_commit(root: &str, action: impl FnOnce() + Send + 'static) {
    AFTER_TEST_COMMIT
        .lock()
        .unwrap()
        .insert(root.into(), Box::new(action));
}

#[cfg(test)]
static TEST_COMMANDS: std::sync::Mutex<std::collections::BTreeMap<String, Vec<Vec<String>>>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());
#[cfg(test)]
fn test_root_key(root: &str) -> String {
    #[cfg(windows)]
    {
        crate::strip_verbatim_prefix(root)
            .replace('\\', "/")
            .to_lowercase()
    }
    #[cfg(not(windows))]
    {
        root.to_string()
    }
}
#[cfg(test)]
pub(crate) fn capture_commands(root: &str) {
    TEST_COMMANDS
        .lock()
        .unwrap()
        .insert(test_root_key(root), Vec::new());
}
#[cfg(test)]
pub(crate) fn take_commands(root: &str) -> Vec<Vec<String>> {
    TEST_COMMANDS
        .lock()
        .unwrap()
        .remove(&test_root_key(root))
        .unwrap_or_default()
}

/// Use the companion belonging to the configured SVN installation. This reads
/// local BASE metadata; it does not contact a repository or modify files.
pub(super) async fn execute_svnversion(path: &str) -> Result<String, SvnError> {
    let svn = current_svn_executable()?;
    let name = if cfg!(windows) {
        "svnversion.exe"
    } else {
        "svnversion"
    };
    let executable = svn
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.join(name))
        .unwrap_or_else(|| PathBuf::from(name));
    let mut cmd = Command::new(executable);
    cmd.args(["--no-newline", "."])
        .current_dir(path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);
    #[cfg(unix)]
    cmd.env(
        "LC_ALL",
        if cfg!(target_os = "macos") {
            "en_US.UTF-8"
        } else {
            "C.UTF-8"
        },
    );
    collect_command_output(&mut cmd).await
}

pub async fn configure_svn_executable(executable: Option<&str>) -> Result<String, SvnError> {
    let executable = normalize_svn_executable(executable);

    let version = execute_svn_inner(executable.clone(), &["--version", "--quiet"], None).await?;

    let mut configured = svn_executable_lock()
        .write()
        .map_err(|_| SvnError::CommandFailed("SVN 可执行文件配置锁已损坏".to_string()))?;
    *configured = executable;
    Ok(version.trim().to_string())
}

/// svnmucc's cp fails atomically if DST exists; svn copy may instead nest SRC
/// beneath it when another client creates DST after a preflight check.
pub(crate) async fn copy_repository(
    path: &str,
    source: &str,
    revision: u64,
    destination: &str,
    message: &str,
) -> Result<String, SvnError> {
    let svn = current_svn_executable()?;
    let name = if cfg!(windows) {
        "svnmucc.exe"
    } else {
        "svnmucc"
    };
    let executable = svn
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.join(name))
        .unwrap_or_else(|| PathBuf::from(name));
    execute_svn_inner(
        executable,
        &[
            "-m",
            message,
            "cp",
            &revision.to_string(),
            source,
            destination,
        ],
        Some(path),
    )
    .await
    .map_err(|error| match error {
        SvnError::SvnNotFound => SvnError::CommandFailed(
            "Atomic repository copy requires svnmucc alongside the configured SVN executable"
                .into(),
        ),
        other => other,
    })
}

fn normalize_svn_executable(executable: Option<&str>) -> PathBuf {
    executable
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("svn"))
}

fn svn_executable_lock() -> &'static RwLock<PathBuf> {
    SVN_EXECUTABLE.get_or_init(|| RwLock::new(PathBuf::from("svn")))
}

pub(super) fn current_svn_executable() -> Result<PathBuf, SvnError> {
    svn_executable_lock()
        .read()
        .map(|path| path.clone())
        .map_err(|_| SvnError::CommandFailed("SVN 可执行文件配置锁已损坏".to_string()))
}

fn build_command_args(args: &[String]) -> Vec<String> {
    let mut command_args = vec!["--non-interactive".to_string()];
    if args.first().is_some_and(|subcommand| subcommand == "diff") {
        command_args.push("--internal-diff".into());
    }
    command_args.extend(args.iter().cloned());
    command_args
}

async fn execute_svn_inner(
    executable: PathBuf,
    args: &[&str],
    path: Option<&str>,
) -> Result<String, SvnError> {
    let args_vec: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    let mut cmd = Command::new(&executable);
    cmd.args(build_command_args(&args_vec));
    // SVN converts paths and messages using the process locale. Desktop launches
    // may inherit no locale, an ASCII locale, or a non-UTF-8 locale even though
    // Rust passes UTF-8 arguments. Override LC_ALL (which takes precedence over
    // LANG and LC_CTYPE) for the child only, keeping its output UTF-8 as well.
    #[cfg(unix)]
    {
        // macOS ships en_US.UTF-8; C.UTF-8 is available on Linux without
        // installing or generating an additional language locale.
        #[cfg(target_os = "macos")]
        const SVN_LOCALE: &str = "en_US.UTF-8";
        #[cfg(not(target_os = "macos"))]
        const SVN_LOCALE: &str = "C.UTF-8";
        cmd.env("LC_ALL", SVN_LOCALE);
    }
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    // Wait for SVN to exit naturally. Kill the child if the command future
    // itself is dropped so an abandoned operation does not keep running.
    cmd.kill_on_drop(true);
    if let Some(path) = path {
        cmd.current_dir(path);
    }

    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let output = if args.iter().any(|arg| {
        matches!(
            *arg,
            "switch"
                | "merge"
                | "update"
                | "commit"
                | "checkout"
                | "revert"
                | "add"
                | "resolve"
                | "cleanup"
        )
    }) {
        collect_streamed_output(&mut cmd, path.unwrap_or("")).await?
    } else {
        collect_command_output(&mut cmd).await?
    };
    if output.trim().is_empty() && always_prints_output(&args_vec) {
        return Err(SvnError::CommandFailed(format!(
            "SVN 命令成功退出但没有任何输出：svn {}\n{} 的输出未能送达 ForkSVN，可能是透明加密或数据防泄漏软件的进程策略所致。请联系管理员，将 ForkSVN 及其启动的 SVN 程序加入策略。",
            args_vec.join(" "),
            executable.display()
        )));
    }
    Ok(output)
}

/// Commands whose successful output is never empty. With some transparent
/// encryption agents, `svn.exe` started by an unlisted parent exits with 0 without
/// delivering any stdout. The XML parsers accept empty input, so this would
/// otherwise look like a clean working copy. Report it rather than work around it:
/// the agent's policy is the owner's to change.
fn always_prints_output(args: &[String]) -> bool {
    args.iter().any(|arg| arg == "--xml" || arg == "--version")
}

async fn collect_command_output(cmd: &mut Command) -> Result<String, SvnError> {
    let output = cmd.output().await.map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            SvnError::SvnNotFound
        } else {
            SvnError::CommandFailed(error.to_string())
        }
    })?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    if output.status.success() {
        Ok(stdout)
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        Err(SvnError::CommandFailed(format!("{}\n{}", stdout, stderr)))
    }
}

async fn drain_stream(
    reader: impl tokio::io::AsyncRead + Unpin,
    mut emit: impl FnMut(&[u8]),
) -> std::io::Result<Vec<u8>> {
    use tokio::io::{AsyncBufReadExt, BufReader};
    use tokio::time::{timeout_at, Instant};
    let mut reader = BufReader::new(reader);
    let mut all = Vec::new();
    let mut line = Vec::new();
    let mut pending = Vec::new();
    let mut flush_at = None;
    loop {
        // This deadline only flushes buffered output. read_until keeps any
        // partial line in the buffer, and the child keeps running.
        let read = reader.read_until(b'\n', &mut line);
        if let Some(deadline) = flush_at {
            match timeout_at(deadline, read).await {
                Ok(result) => {
                    result?;
                }
                Err(_) => {
                    emit(&pending);
                    pending.clear();
                    flush_at = None;
                    continue;
                }
            }
        } else {
            read.await?;
        }
        if line.is_empty() {
            break;
        }
        if all.is_empty() {
            emit(&line);
        } else {
            pending.extend_from_slice(&line);
            if pending.len() >= 8192 || flush_at.is_some_and(|deadline| Instant::now() >= deadline)
            {
                emit(&pending);
                pending.clear();
                flush_at = None;
            } else {
                flush_at.get_or_insert_with(|| Instant::now() + Duration::from_millis(80));
            }
        }
        all.append(&mut line);
    }
    if !pending.is_empty() {
        emit(&pending);
    }
    Ok(all)
}

async fn collect_streamed_output(cmd: &mut Command, workspace: &str) -> Result<String, SvnError> {
    let mut child = cmd.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            SvnError::SvnNotFound
        } else {
            SvnError::CommandFailed(e.to_string())
        }
    })?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| SvnError::CommandFailed("Missing stdout pipe".into()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| SvnError::CommandFailed("Missing stderr pipe".into()))?;
    let stdout_workspace = workspace.to_owned();
    let stderr_workspace = workspace.to_owned();
    let mut out_task = tokio::spawn(drain_stream(stdout, move |text| {
        crate::workflows::command_output(&stdout_workspace, &String::from_utf8_lossy(text));
    }));
    let mut err_task = tokio::spawn(drain_stream(stderr, move |text| {
        crate::workflows::command_output(&stderr_workspace, &String::from_utf8_lossy(text));
    }));
    let result = async {
        let status = child.wait().await?;
        let out = (&mut out_task).await.map_err(std::io::Error::other)??;
        let err = (&mut err_task).await.map_err(std::io::Error::other)??;
        Ok::<_, std::io::Error>((status, out, err))
    }
    .await;
    out_task.abort();
    err_task.abort();
    let (status, out, err) = result.map_err(|e| SvnError::CommandFailed(e.to_string()))?;
    let out = String::from_utf8_lossy(&out).into_owned();
    if status.success() {
        Ok(out)
    } else {
        Err(SvnError::CommandFailed(format!(
            "{out}\n{}",
            String::from_utf8_lossy(&err)
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn streaming_output_reaches_the_ui_while_svn_is_silent() {
        use tokio::io::AsyncWriteExt;
        use tokio::time::{timeout, Instant};

        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let (mut writer, reader) = tokio::io::duplex(256);
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let task = tokio::spawn(drain_stream(reader, move |bytes| {
                tx.send(bytes.to_vec()).unwrap();
            }));
            let started = Instant::now();
            writer.write_all(b"Updating '.':\n").await.unwrap();
            let first = timeout(Duration::from_secs(2), rx.recv()).await.unwrap();
            assert_eq!(first.as_deref(), Some(&b"Updating '.':\n"[..]));
            let first_ms = started.elapsed().as_secs_f64() * 1000.;
            writer.write_all(b"U    asset\npartial").await.unwrap();
            let second = timeout(Duration::from_secs(2), rx.recv()).await.unwrap();
            assert_eq!(second.as_deref(), Some(&b"U    asset\n"[..]));
            println!(
                "first_line_ms={first_ms:.1} second_line_ms={:.1} child_still_running=true",
                started.elapsed().as_secs_f64() * 1000.
            );
            assert!(!task.is_finished());
            writer.write_all(b" line").await.unwrap();
            drop(writer);
            assert_eq!(
                task.await.unwrap().unwrap(),
                b"Updating '.':\nU    asset\npartial line"
            );
            assert_eq!(rx.recv().await.as_deref(), Some(&b"partial line"[..]));
        });
    }

    #[test]
    fn streaming_output_preserves_stdout_and_nonzero_stderr() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        #[cfg(windows)]
        let mut command = {
            let mut cmd = Command::new("cmd");
            cmd.args([
                "/D",
                "/C",
                "echo synthetic-stdout & echo synthetic-stderr 1>&2 & exit /b 7",
            ]);
            cmd
        };
        #[cfg(not(windows))]
        let mut command = {
            let mut cmd = Command::new("sh");
            cmd.args([
                "-c",
                "printf synthetic-stdout; printf synthetic-stderr >&2; exit 7",
            ]);
            cmd
        };
        command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let error = runtime
            .block_on(collect_streamed_output(&mut command, "synthetic-test-only"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("synthetic-stdout"));
        assert!(error.contains("synthetic-stderr"));
    }

    #[test]
    fn empty_output_is_only_an_error_for_commands_that_always_print() {
        let args = |list: &[&str]| list.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
        assert!(always_prints_output(&args(&["status", "--xml"])));
        assert!(always_prints_output(&args(&["info", "--xml"])));
        assert!(always_prints_output(&args(&["--version", "--quiet"])));
        assert!(!always_prints_output(&args(&["diff"])));
        assert!(!always_prints_output(&args(&[
            "info",
            "--show-item",
            "revision"
        ])));
    }

    // A stand-in for the affected Windows behaviour: exit 0 with no stdout.
    #[cfg(unix)]
    #[test]
    fn silent_svn_is_reported_instead_of_parsed_as_a_clean_working_copy() {
        use std::os::unix::fs::PermissionsExt;
        let directory =
            std::env::temp_dir().join(format!("orcasvn-silent-svn-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let fake = directory.join("svn");
        std::fs::write(&fake, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let status = runtime.block_on(execute_svn_inner(fake.clone(), &["status", "--xml"], None));
        assert!(status.unwrap_err().to_string().contains("没有任何输出"));
        let diff = runtime.block_on(execute_svn_inner(fake, &["diff"], None));
        assert_eq!(diff.unwrap(), "");
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn non_ascii_paths_work_without_a_utf8_parent_locale() {
        const CHILD_MARKER: &str = "ORCASVN_ENCODING_TEST_CHILD";
        if std::env::var_os(CHILD_MARKER).is_none() {
            for executable in ["svn", "svnadmin"] {
                if std::process::Command::new(executable)
                    .arg("--version")
                    .output()
                    .is_err()
                {
                    eprintln!("Skipping encoding regression test: {executable} is unavailable");
                    return;
                }
            }
            // Isolate parent locale changes from other tests running in parallel.
            for locale in [None, Some("C"), Some("invalid_ORCASVN_locale")] {
                let mut child = std::process::Command::new(std::env::current_exe().unwrap());
                child.args([
                    "--exact",
                    "svn::executor::tests::non_ascii_paths_work_without_a_utf8_parent_locale",
                    "--nocapture",
                ]);
                child.env(CHILD_MARKER, "1");
                for variable in ["LC_ALL", "LC_CTYPE", "LANG"] {
                    match locale {
                        Some(value) => {
                            child.env(variable, value);
                        }
                        None => {
                            child.env_remove(variable);
                        }
                    }
                }
                let output = child.output().unwrap();
                assert!(
                    output.status.success(),
                    "encoding regression failed with parent locale {locale:?}:\n{}\n{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            return;
        }

        let directory = std::env::temp_dir().join(format!(
            "orcasvn-encoding-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(directory.clone());
        let repository = directory.join("repository");
        let created = std::process::Command::new("svnadmin")
            .arg("create")
            .arg(&repository)
            .output()
            .unwrap();
        assert!(created.status.success());
        let url = format!("file://{}", repository.to_str().unwrap());
        let wc = directory.join("工作副本");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let run = |args: &[&str], path: Option<&str>| {
            runtime
                .block_on(execute_svn_inner(PathBuf::from("svn"), args, path))
                .unwrap()
        };
        run(&["checkout", &url, wc.to_str().unwrap()], None);
        std::fs::create_dir(wc.join("子目录")).unwrap();
        std::fs::write(wc.join("子目录/文件.xlsx"), "中文内容").unwrap();
        run(&["add", "子目录"], Some(wc.to_str().unwrap()));
        run(
            &["commit", "-m", "提交中文文件", "子目录/文件.xlsx", "子目录"],
            Some(wc.to_str().unwrap()),
        );
        let log = run(&["log", "--xml", "-v", &url], None);
        assert!(log.contains("提交中文文件"));
        assert!(log.contains("/子目录/文件.xlsx"));
        let second_wc = directory.join("第二副本");
        run(
            &[
                "checkout",
                &format!("{url}/子目录"),
                second_wc.to_str().unwrap(),
            ],
            None,
        );
        assert_eq!(
            std::fs::read_to_string(second_wc.join("文件.xlsx")).unwrap(),
            "中文内容"
        );
    }

    #[test]
    fn captures_svn_stdout() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("failed to build tokio runtime");

        let result = runtime.block_on(execute_svn(&["--version", "--quiet"], None));

        match result {
            Ok(output) => assert!(!output.trim().is_empty()),
            Err(SvnError::SvnNotFound) => {}
            Err(err) => panic!("unexpected svn executor error: {err}"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn drains_large_stdout_and_stderr_without_blocking() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut command = Command::new("sh");
        command.args([
            "-c",
            "i=0; while [ $i -lt 10000 ]; do echo output; echo error >&2; i=$((i+1)); done",
        ]);
        command.kill_on_drop(true);
        let output = runtime
            .block_on(collect_command_output(&mut command))
            .unwrap();
        assert_eq!(output.lines().count(), 10000);
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "a real SVN commit waits over two minutes for a temporary repository hook"]
    fn svn_commit_can_finish_after_two_minutes() {
        use crate::workflow_tests::{runtime, Fixture};

        let fixture = Fixture::new();
        let head = || {
            fixture
                .svn(None, &["info", "--show-item", "revision", &fixture.url])
                .trim()
                .parse::<u64>()
                .unwrap()
        };
        let before = head();
        std::fs::write(
            fixture.temp.join("repository/hooks/pre-commit.bat"),
            "@echo off\r\npowershell.exe -NoProfile -NonInteractive -Command \"Start-Sleep -Seconds 125\"\r\nexit /b %errorlevel%\r\n",
        )
        .unwrap();
        std::fs::write(
            fixture.root().join("text.txt"),
            "commit after a slow hook\n",
        )
        .unwrap();

        let started = std::time::Instant::now();
        let output = runtime()
            .block_on(execute_svn(
                &["commit", "-m", "verify a slow SVN commit", "text.txt"],
                Some(&fixture.dev),
            ))
            .unwrap();
        let elapsed = started.elapsed();
        assert!(elapsed > Duration::from_secs(120), "{elapsed:?}: {output}");
        assert_eq!(head(), before + 1);
        println!("SVN commit completed in {:.2}s", elapsed.as_secs_f64());
    }

    #[test]
    fn empty_executable_uses_default_command() {
        assert_eq!(normalize_svn_executable(Some("   ")), Path::new("svn"));
        assert_eq!(normalize_svn_executable(None), Path::new("svn"));
    }

    #[test]
    fn configured_executable_is_trimmed() {
        assert_eq!(
            normalize_svn_executable(Some("  C:\\Tools\\svn.exe  ")),
            Path::new("C:\\Tools\\svn.exe")
        );
    }

    #[test]
    fn global_options_precede_target_separator() {
        let args = vec![
            "diff".to_string(),
            "-c".to_string(),
            "12".to_string(),
            "--".to_string(),
            "https://example.test/repo/file@12".to_string(),
        ];

        assert_eq!(
            build_command_args(&args),
            [
                "--non-interactive",
                "--internal-diff",
                "diff",
                "-c",
                "12",
                "--",
                "https://example.test/repo/file@12"
            ]
        );
    }
}
