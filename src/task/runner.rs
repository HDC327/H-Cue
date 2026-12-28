use super::*;
use std::{
    io::{BufRead, BufReader, Seek, SeekFrom, Write},
    os::windows::{io::AsRawHandle, process::CommandExt},
    process::{Command, Stdio},
    time::Instant,
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE, SYSTEMTIME},
    System::{JobObjects::*, SystemInformation::GetLocalTime, Threading::CREATE_NO_WINDOW},
};

pub(super) enum Exit {
    Complete,
    Limited(String),
}
const TIMEOUT: Duration = Duration::from_secs(45 * 60);

fn git(cwd: &Path, args: &[&str]) -> R<String> {
    let output = Command::new("git.exe")
        .current_dir(cwd)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .output()
        .map_err(|_| "无法运行 Git")?;
    if !output.status.success() {
        return Err("Git 操作失败".into());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}
fn canonical(path: &Path) -> R<PathBuf> {
    let p = path.canonicalize().map_err(|_| "路径不存在")?;
    let s = p.to_str().ok_or("路径编码异常")?;
    // Git for Windows and session matching expect ordinary drive paths.
    if let Some(unc) = s.strip_prefix(r"\\?\UNC\") {
        return Ok(format!(r"\\{unc}").into());
    }
    Ok(s.strip_prefix(r"\\?\").unwrap_or(s).into())
}
pub(super) fn validate(path: &Path, new_spec: bool) -> R<(PathBuf, Option<PathBuf>)> {
    let path = canonical(path)?;
    let cwd = if new_spec {
        if !path.is_file()
            || !path
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("md"))
        {
            return Err("请选择 .md 任务文档".into());
        }
        path.parent().ok_or("路径无效")?
    } else {
        &path
    };
    let repo =
        git(cwd, &["rev-parse", "--show-toplevel"]).map_err(|_| "请选择 Git 仓库里的路径")?;
    if new_spec {
        Ok((canonical(Path::new(&repo))?, Some(path)))
    } else {
        Ok((path, None))
    }
}
pub(super) fn worktree(id: &str) -> PathBuf {
    std::env::temp_dir().join("hcue-wt").join(id)
}
pub(super) fn branch(t: &Task) -> String {
    let mut st = SYSTEMTIME::default();
    unsafe { GetLocalTime(&mut st) }
    let slug: String = t
        .spec_path
        .as_ref()
        .unwrap()
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == '-')
        .take(12)
        .collect();
    let suffix = &t.id[t.id.len().saturating_sub(7)..];
    format!(
        "hcue/{:04}{:02}{:02}-{:02}{:02}-{}-{suffix}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, slug
    )
}
fn owned(t: &Task) -> R<&Path> {
    let path = t.worktree_path.as_deref().ok_or("找不到副桌")?;
    if path != worktree(&t.id)
        || !t.branch.starts_with("hcue/")
        || git(path, &["branch", "--show-current"])? != t.branch
        || canonical(Path::new(&git(path, &["rev-parse", "--show-toplevel"])?))? != canonical(path)?
    {
        return Err("副桌已变动，请检查".into());
    }
    Ok(path)
}
pub(super) fn discard(t: &Task) -> R<()> {
    let path = owned(t)?;
    git(
        &t.repo_root,
        &[
            "worktree",
            "remove",
            "--force",
            path.to_str().ok_or("路径异常")?,
        ],
    )
    .map_err(|_| "副桌清理失败，请检查")?;
    Ok(())
}

fn spec_name(t: &Task) -> String {
    format!(".hcue-{}.md", t.id)
}
fn copy_new(src: &Path, dest: &Path, readonly: bool) -> R<()> {
    if !fs::symlink_metadata(src).is_ok_and(|m| m.is_file()) {
        return Err("任务文件异常".into());
    }
    let mut input = fs::File::open(src).map_err(|_| "文件无法读取")?;
    let mut out = fs::File::create_new(dest).map_err(|_| "副桌文件冲突")?;
    std::io::copy(&mut input, &mut out).map_err(|_| "副桌复制失败")?;
    if readonly {
        let mut permissions = out.metadata().map_err(|_| "文件属性异常")?.permissions();
        permissions.set_readonly(true);
        out.set_permissions(permissions)
            .map_err(|_| "无法设为只读")?;
    }
    Ok(())
}
fn prepare(t: &Task) -> R<()> {
    let wt = t.worktree_path.as_ref().ok_or("副桌路径无效")?;
    if wt.exists() {
        return Err("副桌路径已存在".into());
    }
    git(
        &t.repo_root,
        &[
            "worktree",
            "add",
            "-b",
            &t.branch,
            wt.to_str().ok_or("路径异常")?,
            "HEAD",
        ],
    )
    .map_err(|_| "副桌创建失败")?;
    let wt = owned(t)?;
    // Always use the selected bytes, including untracked and locally edited specs.
    copy_new(t.spec_path.as_ref().unwrap(), &wt.join(spec_name(t)), false)?;
    for name in [".env", ".env.local"] {
        let src = t.repo_root.join(name);
        if src.is_file()
            && git(&t.repo_root, &["ls-files", "--", name])?.is_empty()
            && !wt.join(name).exists()
        {
            copy_new(&src, &wt.join(name), true)?;
        }
    }
    Ok(())
}
// A sandboxed agent may write project files but cannot lock the linked Git index.
// Accept only an explicit, verified file list inside this brand-new worktree.
fn commit_manifest(wt: &Path, t: &Task) -> R<()> {
    let manifest = wt.join(format!(".hcue-{}.json", t.id));
    if !manifest.exists() {
        return Ok(());
    }
    let invalid = "提交清单无效，保留副桌";
    let meta = fs::symlink_metadata(&manifest).map_err(|_| invalid)?;
    if !meta.is_file() || meta.len() > 65536 {
        return Err(invalid.into());
    }
    let v: Value =
        serde_json::from_slice(&fs::read(&manifest).map_err(|_| invalid)?).map_err(|_| invalid)?;
    let files = v["files"].as_array().ok_or(invalid)?;
    if v["verified"] != true
        || files.is_empty()
        || !git(wt, &["diff", "--cached", "--name-only"])?.is_empty()
    {
        return Err(invalid.into());
    }
    let mut args = vec!["--literal-pathspecs", "add", "-A", "--"];
    for file in files {
        let name = file.as_str().ok_or(invalid)?;
        let mut path = wt.to_owned();
        for part in name.split(['/', '\\']) {
            let lower = part.to_ascii_lowercase();
            if part.is_empty()
                || part.ends_with(['.', ' '])
                || part.contains([':', '\0'])
                || lower == ".git"
                || lower.starts_with(".env")
                || lower.starts_with(".hcue-")
            {
                return Err(invalid.into());
            }
            path.push(part);
            if fs::symlink_metadata(&path).is_ok_and(|m| m.is_symlink()) {
                return Err(invalid.into());
            }
        }
        if path.is_dir() || (path.exists() && !canonical(&path)?.starts_with(canonical(wt)?)) {
            return Err(invalid.into());
        }
        args.push(name);
    }
    git(wt, &args).map_err(|_| "成果暂存失败，保留副桌")?;
    git(wt, &["commit", "-m", &format!("H-Cue: {}", t.name())])
        .map_err(|_| "本地提交失败，保留副桌")?;
    fs::remove_file(manifest).map_err(|_| "提交清单清理失败")?;
    Ok(())
}
fn finish(t: &Task, base: &str) -> R<()> {
    let wt = owned(t)?;
    if git(wt, &["rev-parse", "HEAD"])? == base {
        commit_manifest(wt, t)?;
    }
    let tip = git(wt, &["rev-parse", "HEAD"])?;
    if tip == base || git(&t.repo_root, &["rev-parse", &t.branch])? != tip {
        return Err("没有新提交，保留副桌".into());
    }
    let doc = spec_name(t);
    if !git(wt, &["ls-files", "--", &doc])?.is_empty() {
        return Err("任务文档被提交，请检查".into());
    }
    let _ = fs::remove_file(wt.join(doc));
    for name in [".env", ".env.local"] {
        if git(wt, &["ls-tree", base, "--", name])?.is_empty() {
            if !git(wt, &["ls-files", "--", name])?.is_empty() {
                return Err("环境文件被提交，请检查".into());
            }
            let p = wt.join(name);
            if let Ok(m) = fs::symlink_metadata(&p) {
                if m.is_file() && m.permissions().readonly() {
                    let mut perms = m.permissions();
                    perms.set_readonly(false);
                    fs::set_permissions(&p, perms).map_err(|_| "只读文件清理失败")?;
                    fs::remove_file(p).map_err(|_| "只读文件清理失败")?;
                }
            }
        }
    }
    // Never force-remove uncommitted work on a successful receipt.
    git(
        &t.repo_root,
        &["worktree", "remove", wt.to_str().ok_or("路径异常")?],
    )
    .map_err(|_| "副桌未清理，请检查未提交改动")?;
    Ok(())
}

fn command(pool: usize, t: &Task, resume: bool) -> R<Command> {
    let mut prompt: String = if resume {
        "额度已恢复，请从上次中断处继续完成剩余步骤并汇报结果。不要推送或合并。".into()
    } else {
        format!("请读取当前目录的 {}，按该任务文档完成开发和验收。只在当前副桌内修改，仅提交任务成果到当前分支，禁止提交 .env、.env.local 和该临时任务文档，不要 push 或 merge。完成后汇报提交与验收结果。",spec_name(t))
    };
    if t.spec_path.is_some() {
        prompt.push_str(&format!(r#" 若沙箱限制 Git 索引写入，且所有开发与验收已通过，可以改在当前目录创建 .hcue-{}.json，内容严格为 {{"verified":true,"files":["成果相对路径"]}}，明确列全需提交的文件（不列目录），由 H-Cue 代为本地提交。未验收通过或有其他阻塞时禁止创建此文件。"#,t.id));
        prompt.push_str("本次为无头运行，Git 写入受限，请优先使用上述清单提交，不要调用 git add 或 git commit。仅文本任务使用文件读写工具读回文件验收，避免调用终端。");
    }
    let mut cmd = if pool == 0 {
        let mut c = Command::new(prewarm::executable()?);
        c.arg("exec");
        if resume {
            c.args(["resume", "--last"]);
        } else {
            c.args(["--sandbox", "workspace-write"]);
        }
        c.args(["--json", &prompt]);
        c
    } else {
        let mut c = Command::new(agy::executable()?);
        if resume {
            c.arg("-c");
        }
        c.args([
            "-p",
            &prompt,
            "--model",
            agy::MODELS[pool - 1],
            "--output-format",
            "stream-json",
            "--settings",
            r#"{"useG1Credits":false}"#,
        ]);
        c
    };
    cmd.creation_flags(CREATE_NO_WINDOW).stdin(Stdio::null());
    Ok(cmd)
}

// The job handle is non-inheritable. Closing it also stops descendant tools.
struct Job(HANDLE);
impl Drop for Job {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}
impl Job {
    fn new() -> R<Self> {
        unsafe {
            let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if handle.is_null() {
                return Err("无法创建进程组".into());
            }
            let job = Self(handle);
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of_val(&info) as u32,
            ) == 0
            {
                return Err("进程保护失败".into());
            }
            Ok(job)
        }
    }
}
fn execute(cmd: &mut Command, log: &fs::File, stop: &AtomicBool, timeout: Duration) -> R<bool> {
    if stop.load(Ordering::Acquire) {
        return Err("已中止".into());
    }
    let job = Job::new()?;
    let stream = || log.try_clone().map_err(|_| "日志无法写入");
    let mut child = cmd
        .stdout(stream()?)
        .stderr(stream()?)
        .spawn()
        .map_err(|_| "无法启动 CLI")?;
    if unsafe { AssignProcessToJobObject(job.0, child.as_raw_handle()) } == 0 {
        let _ = child.kill();
        let _ = child.wait();
        return Err("无法保护子进程".into());
    }
    let start = Instant::now();
    loop {
        if let Some(s) = child.try_wait().map_err(|_| "进程状态异常")? {
            return Ok(s.success());
        }
        if stop.load(Ordering::Acquire) || start.elapsed() >= timeout {
            drop(job);
            let _ = child.wait();
            return Err(if stop.load(Ordering::Acquire) {
                "已中止"
            } else {
                "执行超时"
            }
            .into());
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn receipt(file: fs::File, success: bool) -> R<Exit> {
    // stdout/stderr go straight to disk. Cap each parsed record, even without a newline.
    let mut reader = BufReader::new(file);
    let mut line = Vec::with_capacity(65536);
    let (mut done, mut limited, mut login) = (false, false, false);
    loop {
        let buf = reader.fill_buf().map_err(|_| "日志读取失败")?;
        let eof = buf.is_empty();
        let n = buf
            .iter()
            .position(|&x| x == b'\n')
            .map_or(buf.len(), |n| n + 1);
        line.extend_from_slice(&buf[..n.min(65536 - line.len())]);
        let end = eof || buf[n - 1] == b'\n';
        reader.consume(n);
        if !end {
            continue;
        }
        let v: Value = serde_json::from_slice(&line).unwrap_or_default();
        let event = v["type"].as_str().or(v["event"].as_str());
        let result = v["result"]["status"].as_str();
        if event == Some("turn.completed") || (event == Some("result") && result == Some("SUCCESS"))
        {
            if v["result"]["denied_actions"]
                .as_array()
                .is_some_and(|a| !a.is_empty())
            {
                return Err("工具权限受限，请检查".into());
            }
            done = true;
            limited = false;
            login = false;
        } else if matches!(event, Some("turn.failed" | "error" | "result")) || event.is_none() {
            let raw = String::from_utf8_lossy(&line).to_lowercase();
            limited |= raw.starts_with("429");
            login |= raw.starts_with("401");
            if matches!(event, Some("turn.failed" | "result")) {
                done = false
            }
            limited |= [
                "usage limit",
                "usage_limit",
                "rate limit",
                "rate_limit",
                "quota exceeded",
                "quota_exceeded",
                "resource_exhausted",
                "resource exhausted",
                "too many requests",
                "http 429",
                "status 429",
                "code\":429",
                "额度耗尽",
                "限流",
            ]
            .iter()
            .any(|s| raw.contains(s));
            login |= [
                "unauthorized",
                "not logged in",
                "login required",
                "authentication",
                "http 401",
                "status 401",
                "code\":401",
                "登录已过期",
            ]
            .iter()
            .any(|s| raw.contains(s));
        }
        line.clear();
        if eof {
            break;
        }
    }
    if success && done {
        Ok(Exit::Complete)
    } else if limited {
        Ok(Exit::Limited(String::new()))
    } else if login {
        Err("登录已过期".into())
    } else if success {
        Err("未收到完成回执".into())
    } else {
        Err("执行失败，请查看日志".into())
    }
}
fn prune(dir: &Path) {
    let Ok(items) = fs::read_dir(dir) else { return };
    let mut files: Vec<_> = items
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            let id = p.file_stem()?.to_str()?;
            if !id.bytes().all(|c| c.is_ascii_digit() || c == b'-') || p.extension()? != "log" {
                return None;
            }
            Some((e.metadata().ok()?.modified().ok()?, p))
        })
        .collect();
    files.sort_by_key(|x| std::cmp::Reverse(x.0));
    for (_, p) in files.into_iter().skip(10) {
        let _ = fs::remove_file(p);
    }
}
pub(super) fn run(root: &Path, pool: usize, t: &Task, resume: bool, stop: &AtomicBool) -> R<Exit> {
    let dir = root.join("task-logs");
    fs::create_dir_all(&dir).map_err(|_| "无法建立日志目录")?;
    let path = dir.join(format!("{}.log", t.id));
    let mut file = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&path)
        .map_err(|_| "无法写日志")?;
    file.seek(SeekFrom::End(0)).map_err(|_| "日志异常")?;
    writeln!(
        file,
        "\n[{}] pool={pool} resume={resume} branch={}",
        t.attempt_at, t.branch
    )
    .map_err(|_| "日志异常")?;
    let offset = file.stream_position().map_err(|_| "日志异常")?;
    let result: R<Exit> = (|| {
        if stop.load(Ordering::Acquire) {
            return Err("已中止".into());
        }
        let mut cmd = command(pool, t, resume)?;
        if !resume {
            prepare(t)?;
        }
        let cwd = if t.spec_path.is_some() {
            owned(t)?
        } else {
            &t.repo_root
        };
        let base = if t.base.is_empty() {
            git(cwd, &["rev-parse", "HEAD"])?
        } else {
            t.base.clone()
        };
        cmd.current_dir(cwd);
        let success = execute(&mut cmd, &file, stop, TIMEOUT)?;
        let mut input = fs::File::open(&path).map_err(|_| "无法读取回执")?;
        input
            .seek(SeekFrom::Start(offset))
            .map_err(|_| "日志异常")?;
        let exit = receipt(input, success)?;
        if matches!(exit, Exit::Limited(_)) {
            return Ok(Exit::Limited(base));
        }
        if t.spec_path.is_some() {
            finish(t, &base)?
        }
        Ok(exit)
    })();
    let summary = match &result {
        Ok(Exit::Complete) => "完成",
        Ok(Exit::Limited(_)) => "限流暂停",
        Err(e) => e,
    };
    let _ = writeln!(file, "\n[{}] {summary}", prewarm::now());
    drop(file);
    prune(&dir);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn error_receipts_ignore_task_content_and_bound_long_lines() {
        let root = std::env::temp_dir().join(unique_id());
        fs::create_dir(&root).unwrap();
        let path = root.join("receipt");
        let check = |text: &str, ok: bool| {
            fs::write(&path, text).unwrap();
            receipt(fs::File::open(&path).unwrap(), ok)
        };
        assert!(matches!(
            check(
                r#"{"type":"turn.failed","error":{"message":"usage limit"}}"#,
                false
            ),
            Ok(Exit::Limited(_))
        ));
        assert!(matches!(
            check(
                r#"{"event":"result","result":{"status":"ERROR","error":"RESOURCE_EXHAUSTED"}}"#,
                true
            ),
            Ok(Exit::Limited(_))
        ));
        assert!(check(r#"{"type":"item.completed","text":"rate limit"}"#, false).is_err());
        assert!(matches!(check("401 Unauthorized",false),Err(s) if s=="登录已过期"));
        assert!(check("", true).is_err());
        assert!(check(
            r#"{"event":"result","result":{"status":"SUCCESS","denied_actions":[{}]}}"#,
            true
        )
        .is_err());
        assert!(matches!(
            check(
                &format!(
                    "{}\n{{\"type\":\"turn.completed\"}}\n",
                    "x".repeat(2_000_000)
                ),
                true
            ),
            Ok(Exit::Complete)
        ));
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn keep_only_ten_task_logs() {
        let dir = std::env::temp_dir().join(unique_id());
        fs::create_dir(&dir).unwrap();
        for i in 0..13 {
            fs::write(dir.join(format!("{i}.log")), b"x").unwrap();
        }
        fs::write(dir.join("other.log"), b"x").unwrap();
        prune(&dir);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 11);
        assert!(dir.join("other.log").exists());
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn timeout_kills_child_without_waiting_45_minutes() {
        assert_eq!(TIMEOUT.as_secs(), 2700);
        let path = std::env::temp_dir().join(unique_id());
        let file = fs::File::create(&path).unwrap();
        let mut cmd = Command::new("ping.exe");
        cmd.args(["-n", "12", "127.0.0.1"])
            .creation_flags(CREATE_NO_WINDOW);
        let start = Instant::now();
        assert_eq!(
            execute(
                &mut cmd,
                &file,
                &AtomicBool::new(false),
                Duration::from_millis(200)
            ),
            Err("执行超时".into())
        );
        assert!(start.elapsed() < Duration::from_secs(5));
        drop(file);
        fs::remove_file(path).unwrap();
    }
    #[test]
    fn verified_manifest_only_allows_named_files_inside_worktree() {
        let root = std::env::temp_dir().join(unique_id());
        fs::create_dir(&root).unwrap();
        git(&root, &["init", "-q"]).unwrap();
        let task=Task::parse(&json!({"kind":"new_spec","id":"1","repo_root":root,"spec_path":root.join("spec.md"),"status":"Armed","fire_at":300,"attempt_at":0,"branch":"","summary":"","resume_opt_in":false})).unwrap();
        for f in [
            ".env",
            ".ENV.local",
            "../file.txt",
            ".git/config",
            "folder",
            "C:\\test",
            ":(glob)*",
            ".hcue-1.md",
            "*",
        ] {
            fs::write(
                root.join(".hcue-1.json"),
                json!({"verified":true,"files":[f]}).to_string(),
            )
            .unwrap();
            assert!(commit_manifest(&root, &task).is_err(), "{f}");
        }
        fs::remove_dir_all(root).unwrap();
    }
}
