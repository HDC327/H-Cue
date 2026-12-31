use super::*;
use std::{
    io::{BufRead, BufReader, Write},
    os::windows::{io::AsRawHandle, process::CommandExt},
    process::{Command, Stdio},
    time::Instant,
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE, SYSTEMTIME},
    System::{JobObjects::*, SystemInformation::GetLocalTime, Threading::CREATE_NO_WINDOW},
};

#[derive(Debug,PartialEq)]
pub(super) enum Exit {
    Complete,
    Reply,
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
// Recognize only an explicit contract. A generic "done" must never turn
// a failed development task into a successful one.
fn reply_target(doc:&str)->Option<&str>{
    let line=doc.trim_start_matches('\u{feff}').trim();
    let expected=line.strip_prefix("Say ").or_else(||line.strip_prefix("Reply "))
        .and_then(|s|s.strip_suffix(" only. No tools.").or_else(||s.strip_suffix(" only.")))
        .or_else(||line.strip_prefix("只回复").map(|s|s.trim_end_matches('。')))
        .or_else(||line.strip_prefix("<!-- hcue:reply-only -->"))?.trim();
    (!expected.is_empty() && expected.chars().count()<=128 && !expected.contains(['\n','\r'])).then_some(expected)
}
fn finish(t: &Task, base: &str, reply:bool) -> R<()> {
    let wt = owned(t)?;
    if !reply && git(wt, &["rev-parse", "HEAD"])? == base {
        commit_manifest(wt, t)?;
    }
    let tip = git(wt, &["rev-parse", "HEAD"])?;
    if reply && tip!=base {return Err("纯回复任务产生了提交，请检查".into())}
    if (!reply && tip == base) || git(&t.repo_root, &["rev-parse", &t.branch])? != tip {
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
    if reply && !git(wt,&["status","--porcelain","--ignored","--untracked-files=all"])?.is_empty(){
        return Err("纯回复任务修改了文件，保留副桌".into())
    }
    // Never force-remove uncommitted work on a successful receipt.
    git(
        &t.repo_root,
        &["worktree", "remove", wt.to_str().ok_or("路径异常")?],
    )
    .map_err(|_| "副桌未清理，请检查未提交改动")?;
    if reply {
        // Delete only the empty ref, guarded by its original object id.
        git(&t.repo_root,&["update-ref","-d",&format!("refs/heads/{}",t.branch),base])
            .map_err(|_|"纯回复已完成，空分支未清理")?;
    }
    Ok(())
}

fn prompt_for(t:&Task,resume:bool)->String {
    let mut prompt: String = if resume {
        "额度已恢复，请从上次中断处继续完成剩余步骤并汇报结果。不要推送或合并。".into()
    } else {
        format!("请读取当前目录的 {}，按该任务文档完成开发和验收。只在当前副桌内修改，仅提交任务成果到当前分支，禁止提交 .env、.env.local 和该临时任务文档，不要 push 或 merge。完成后汇报提交与验收结果。",spec_name(t))
    };
    if t.spec_path.is_some() {
        prompt.push_str(&format!(r#" 若沙箱限制 Git 索引写入，且所有开发与验收已通过，可以改在当前目录创建 .hcue-{}.json，内容严格为 {{"verified":true,"files":["成果相对路径"]}}，明确列全需提交的文件（不列目录），由 H-Cue 代为本地提交。未验收通过或有其他阻塞时禁止创建此文件。"#,t.id));
        prompt.push_str("本次为无头运行，Git 写入受限，请优先使用上述清单提交，不要调用 git add 或 git commit。仅文本任务使用文件读写工具读回文件验收，避免调用终端。");
    }
    prompt
}
fn command(pool: usize, t: &Task, resume: bool, expected:Option<&str>) -> R<Command> {
    let prompt=if let Some(answer)=expected {
        format!("仅原样回复下列文本，不要使用任何工具或修改文件。只输出引号内的文本内容。\n{}",json!(answer))
    } else {prompt_for(t,resume)};
    let mut cmd = if pool == 0 {
        let mut c = Command::new(prewarm::executable()?);
        // A standalone CLI has its own Windows sandbox. Desktop IPC handles
        // belong to the host turn and cannot provision a child CLI runtime.
        for key in ["CODEX_APP_RUNTIME_CLI_PATH","CODEX_APP_TOOLS_PIPE_PATH",
            "CODEX_MCP_PARENT_BINDING","CODEX_MCP_PARENT_PID","CODEX_INTERNAL_ORIGINATOR_OVERRIDE",
            "CODEX_THREAD_ID","CODEX_SESSION_ID","CODEX_TOOL_CALL_ID","CODEX_WINDOWS_SANDBOX_PACKAGE_FAMILY",
            "CODEX_WINDOWS_REGISTERED_CORE"] {
            c.env_remove(key);
        }
        c.arg("exec");
        if resume {
            c.arg("resume");
            if !t.model.is_empty() {
                c.args(["-m", &t.model]);
            }
            if !t.effort.is_empty() {
                c.args(["-c", &format!("model_reasoning_effort=\"{}\"", t.effort)]);
            }
            c.args(["--json", &t.session, &prompt]);
        } else {
            c.args(["--sandbox", if expected.is_some(){"read-only"}else{"workspace-write"}]);
            if !t.model.is_empty() {
                c.args(["-m", &t.model]);
            }
            if !t.effort.is_empty() {
                c.args(["-c", &format!("model_reasoning_effort=\"{}\"", t.effort)]);
            }
            c.args(["--json", &prompt]);
        }
        c
    } else {
        if t.model.trim().is_empty() {
            return Err("未选择执行模型，请重新预约".into());
        }
        let mut c = Command::new(agy::executable()?);
        if resume {
            c.args(["--conversation", &t.session]);
        } else {
            c.args(["--mode", if expected.is_some(){"plan"}else{"auto"}]);
        }
        c.args([
            "-p",
            &prompt,
            "--model",
            &t.model,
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

#[derive(Default)]
struct Receipt {
 answer:String, used_tool:bool,
 session:String, started:bool, done:bool, quota:bool, login:bool, occupied:bool,
 denied:bool, transient:bool, mismatch:bool, provisioning:bool,
}
impl Receipt{
 fn push(&mut self,line:&[u8],stderr:bool){
 let raw=String::from_utf8_lossy(line);
 if stderr {
 self.provisioning |= raw.contains("app runtime provisioning service is unavailable");
 self.occupied |= raw.contains("already has an active writer") && raw.contains("thread");
 self.login |= raw.starts_with("401")||raw.contains("not logged in");
 return
 }
 let Ok(v)=serde_json::from_slice::<Value>(line) else{return};
 let event=v["type"].as_str().or_else(||v["event"].as_str()).unwrap_or("");
 if let Some(id)=v["thread_id"].as_str().or_else(||v["conversation_id"].as_str()).or_else(||v["result"]["conversation_id"].as_str()).filter(|s|sessions::valid(s)){
 self.mismatch|=!self.session.is_empty() && self.session!=id;
 self.session=id.into();
 }
 if matches!(event,"item.started"|"item.completed") {
     match v["item"]["type"].as_str(){
        Some("agent_message") if event=="item.completed"=>self.answer=v["item"]["text"].as_str().unwrap_or("").into(),
        Some("error"|"reasoning"|"agent_message")=>{},
        _=>self.used_tool=true,
     }
 }
 if event=="step_update" && v["step_update"]["step_type"]=="tool"{self.used_tool=true}
 match event {
 "turn.started"|"step_update"=>self.started=true,
 "turn.completed"=>{self.done=true;self.quota=false;},
 "result" if v["result"]["status"]=="SUCCESS"=>{
 self.answer=v["result"]["response"].as_str().unwrap_or("").into();
 self.denied=v["result"]["denied_actions"].as_array().is_some_and(|a|!a.is_empty());
 self.done=true;self.quota=false;
 }
 "turn.failed"|"error"|"result"=>{
 let error=if event=="result"{&v["result"]["error"]}else if v["error"].is_null(){&v["message"]}else{&v["error"]};
 let s=error.to_string().to_lowercase();
 self.quota|=["usagelimitexceeded","usage_limit_reached","usage limit","quota_exceeded","quota exceeded","额度耗尽"].iter().any(|k|s.contains(k));
 self.transient|=["429","rate_limit","rate limit","resource_exhausted"].iter().any(|k|s.contains(k));
 self.login|=s.contains("unauthorized")||s.contains("not logged in")||s.contains("401");
 self.occupied|=s.contains("already has an active writer");
 self.done=false;
 }
 _=>{}
 }
 }
 fn finish(&self,success:bool)->R<Exit>{
 if self.mismatch{return Err("回执对话不匹配".into())}
 if self.denied{return Err("工具权限受限，请检查".into())}
 if self.occupied&&!self.started{return Err(trace::BUSY.into())}
 if success && self.done && !self.session.is_empty() && self.started {return Ok(Exit::Complete)}
 if self.quota{return Ok(Exit::Limited(String::new()))}
 if self.login{return Err("登录已过期".into())}
 if self.transient{return Err("服务限流，待确认".into())}
 Err(trace::UNCERTAIN.into())
 }
}
// Drain both pipes concurrently, bounding the queue AND the size of each record.
fn drain(input:impl std::io::Read+Send+'static,err:bool,tx:std::sync::mpsc::SyncSender<(bool,Vec<u8>)>){
 thread::spawn(move||{
 let mut reader=BufReader::new(input);
 let mut line=Vec::new();
 while let Ok(buf)=reader.fill_buf(){
 if buf.is_empty(){if !line.is_empty(){let _=tx.send((err,line));}break}
 let n=buf.iter().position(|b|*b==b'\n').map_or(buf.len(),|i|i+1);
 let end=buf[n-1]==b'\n';
 line.extend_from_slice(&buf[..n.min(65536-line.len())]);
 reader.consume(n);
 if end && tx.send((err,std::mem::take(&mut line))).is_err(){break}
 }
 });
}
fn execute(cmd:&mut Command, mut log:&fs::File,stop:&AtomicBool,timeout:Duration,mut tr:Option<&mut trace::Trace>,new:bool)->R<Exit>{
 if stop.load(Ordering::Acquire){return Err("已中止".into())}
 let job=Job::new()?;
 let mut child=cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|_|"无法启动 CLI")?;
 if unsafe{AssignProcessToJobObject(job.0,child.as_raw_handle())}==0{
 let _=child.kill();let _=child.wait();return Err("无法保护子进程".into())
 }
 let(tx,rx)=std::sync::mpsc::sync_channel(6);
 drain(child.stdout.take().unwrap(),false,tx.clone());
 drain(child.stderr.take().unwrap(),true,tx);
 let start=Instant::now();
 let mut r=Receipt::default();
 let mut code=None;
 let mut closed=false;
 let mut size=0;
 while code.is_none() || !closed {
 if stop.load(Ordering::Acquire)||start.elapsed()>=timeout{
 drop(job);let _=child.wait();
 return Err(if stop.load(Ordering::Acquire){"已中止"}else{"执行超时"}.into())
 }
 if closed{thread::sleep(Duration::from_millis(50))}else{
 match rx.recv_timeout(Duration::from_millis(100)){
 Ok((err,line))=>{
 if size<4*1024*1024{
 let _=write!(log,"{}",if err{"stderr: "}else{""});let _=log.write_all(&line);size+=line.len();
 }
 r.push(&line,err);
 if let Some(tr)=tr.as_deref_mut(){
 if !r.session.is_empty(){
 if !tr.session.is_empty() && tr.session!=r.session {return Err("回执对话不匹配".into())}
 if tr.session.is_empty(){tr.session=r.session.clone();tr.event("已绑定对话")?}
 if r.started&&!tr.started{
 tr.started=true;tr.event(if new{trace::NEW_STARTED}else{trace::STARTED})?;
 }
 }
 }
 }
 Err(std::sync::mpsc::RecvTimeoutError::Disconnected)=>closed=true,
 _=>{}
 }}
 if code.is_none(){code=child.try_wait().map_err(|_|"进程状态异常")?}
 }
 let code=code.unwrap();
 if let Some(tr)=tr{tr.code(code.code().unwrap_or(-1));tr.provisioning=r.provisioning;tr.answer=std::mem::take(&mut r.answer);tr.used_tool=r.used_tool;}
 r.finish(code.success())
}
#[cfg(test)]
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
    let mut tr=trace::Trace::begin(root,pool,t)?;
    tr.event("额度复核通过")?;
    let out=run_attempt(root,pool,t,resume,stop,&mut tr);
    let summary=match &out {
     Ok(Exit::Reply)=>trace::REPLIED,
     Ok(Exit::Complete) if t.spec_path.is_some()=>"已完成",
     Ok(Exit::Complete)=>"本轮完成",
     Ok(Exit::Limited(_))=>"已限流暂停",
     Err(e)=>e,
    };
    tr.event(summary)?;
    out
}
fn run_attempt(root:&Path,pool:usize,t:&Task,resume:bool,stop:&AtomicBool,tr:&mut trace::Trace)->R<Exit>{
    let dir = root.join("task-logs");
    fs::create_dir_all(&dir).map_err(|_| "无法建立日志目录")?;
    let path = dir.join(format!("{}.log", t.id));
    let file = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&path)
        .map_err(|_| "无法写日志")?;
    let mut file=file;
    use std::io::Seek;
    file.seek(std::io::SeekFrom::End(0)).map_err(|_|"日志异常")?;
    writeln!(file,"\n[{}] pool={pool} resume={resume}",t.attempt_at).map_err(|_|"日志异常")?;
    let result: R<Exit> = (|| {
        if stop.load(Ordering::Acquire) {
            return Err("已中止".into());
        }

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
        let doc=t.spec_path.as_ref().and_then(|_|{
            let p=cwd.join(spec_name(t));
            if fs::metadata(&p).ok()?.len()>4096{return None}
            fs::read_to_string(p).ok()
        });
        let expected=doc.as_deref().and_then(reply_target);
        let mut cmd=command(pool,t,resume,expected)?;
        cmd.current_dir(cwd);
        if resume {
            sessions::check(root,pool,t,cwd,stop)?;
            tr.event("目标复核通过")?;
        }
        tr.event("准备发送")?;
        let exit = match execute(&mut cmd,&file,stop,TIMEOUT,Some(tr),t.spec_path.is_some()) {
            Err(e) if e==trace::BUSY && pool==0 && resume && t.spec_path.is_none() && !tr.started=>{
                tr.event("已有写入方，尝试原客户端")?;
                owner::deliver(root,t,cwd,&prompt_for(t,true),stop,tr)?
            }
            result=>result?,
        };
        if matches!(exit, Exit::Limited(_)) {
            if !tr.session.is_empty(){
             if let Ok(list)=sessions::list(root,pool,Some(&tr.session),None,stop){
              if let Some(s)=list.first().filter(|s|s.bindable()&&s.turn!=t.turn){tr.observed(&s.turn);}
             }
            }
            return Ok(Exit::Limited(base));
        }
        if t.spec_path.is_none()&&tr.provisioning{return Err("运行服务异常，请核实".into())}
        if t.spec_path.is_some() {
            tr.event("本轮完成")?;
            if let Some(answer)=expected{
                if tr.answer.trim()!=answer || tr.used_tool{return Err("纯回复不匹配或使用了工具".into())}
                finish(t,&base,true)?;
                return Ok(Exit::Reply)
            }
            finish(t, &base,false).map_err(|e|if tr.provisioning && e.starts_with("没有新提交"){"运行服务不可用，未提交".to_string()}else{e})?
        }
        Ok(exit)
    })();
    let summary = match &result {
        Ok(Exit::Reply)=>trace::REPLIED,
        Ok(Exit::Complete) => "完成",
        Ok(Exit::Limited(_)) => "限流暂停",
        Err(e) => e,
    };
    let _ = writeln!(file, "\n[{}] {summary}", prewarm::now());
    drop(file);

    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_explicit_reply_specs_can_skip_git_commit(){
        assert_eq!(reply_target("Say B only. No tools."),Some("B"));
        assert_eq!(reply_target("只回复 OK。"),Some("OK"));
        assert_eq!(reply_target("Build a feature. Say B only. No tools."),None);
        assert_eq!(reply_target("只回复 OK\n修改文件"),None);
        let mut r=Receipt::default();
        r.push(br#"{"type":"item.completed","item":{"type":"tool_call"}}"#,false);
        assert!(r.used_tool);
    }
    #[test]
    fn error_receipts_ignore_task_content_and_bound_long_lines() {
        let mut r=Receipt::default();
        r.push(br#"{"type":"item.completed","text":"usage limit"}"#,false);
        assert!(!r.quota);
        r.push(br#"{"type":"turn.failed","error":{"message":"HTTP 429"}}"#,false);
        assert!(r.transient&&!r.quota);
        r.push(br#"{"type":"turn.failed","error":{"message":"usage limit"}}"#,false);
        assert!(matches!(r.finish(false),Ok(Exit::Limited(_))));
        let mut r=Receipt::default();
        r.push(b"Error: thread/resume failed: thread ... already has an active writer",true);
        assert_eq!(r.finish(false).err().unwrap(),trace::BUSY);
        let mut r=Receipt::default();
        r.push(br#"{"type":"turn.completed"}"#,false);
        assert!(r.finish(true).is_err());
        r.push(br#"{"event":"result","result":{"status":"SUCCESS","denied_actions":[{}]}}"#,false);
        assert!(r.denied);
        let (tx,rx)=std::sync::mpsc::sync_channel(2);
        drain(std::io::Cursor::new(format!("{}\nok\n","x".repeat(2_000_000))),false,tx);
        assert_eq!(rx.recv().unwrap().1.len(),65536);
        assert_eq!(rx.recv().unwrap().1,b"ok\n");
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
                Duration::from_millis(200),None,false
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

    #[test]
    fn command_uses_user_selected_model_and_never_falls_back_to_prewarm_model() {
        let mut t = super::super::tests::example("1");
        t.spec_path = Some(t.repo_root.join("spec.md"));
        assert!(command(1, &t, false,None).is_err());
        t.model = "gemini-4-neon-high".into();
        if agy::executable().is_ok() {
            let cmd = command(1, &t, false,None).unwrap();
            let args: Vec<_> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
            assert!(args.windows(2).any(|w| w == ["--model", "gemini-4-neon-high"]));
            assert!(args.windows(2).any(|w| w == ["--mode", "auto"]));
            assert!(!args.iter().any(|a| a == agy::MODELS[0]));
        }
        t.model = "gpt-6.3-astra".into();
        t.effort = "xhigh".into();
        t.session = "01a2bf57-20f0-75c0-ba14-26065a08f73c".into();
        if prewarm::executable().is_ok() {
            let cmd = command(0, &t, false,None).unwrap();
            let args: Vec<_> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
            assert!(cmd.get_envs().any(|(k,v)|k=="CODEX_APP_RUNTIME_CLI_PATH"&&v.is_none()));
            assert!(args.windows(2).any(|w| w==["--sandbox","workspace-write"]));
            assert!(args.windows(2).any(|w| w == ["-m", "gpt-6.3-astra"]));
            assert!(args.windows(2).any(|w| w == ["-c", "model_reasoning_effort=\"xhigh\""]));
            let rcmd = command(0, &t, true,None).unwrap();
            let rargs: Vec<_> = rcmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
            assert_eq!(rargs[0], "exec");
            assert_eq!(rargs[1], "resume");
            assert!(rargs.windows(2).any(|w| w == ["-m", "gpt-6.3-astra"]));
            assert!(rargs.windows(2).any(|w| w == ["-c", "model_reasoning_effort=\"xhigh\""]));
        }
    }
}
