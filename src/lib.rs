use std::{collections::HashSet, fs, io::{Read, Write}, path::{Path, PathBuf}, process::{Command, Stdio}, thread, time::{Duration, Instant, SystemTime, UNIX_EPOCH}};
#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
pub(crate) fn hide_console(cmd: &mut Command) -> &mut Command {
    cmd.creation_flags(0x08000000)
}

#[cfg(not(windows))]
pub(crate) fn hide_console(cmd: &mut Command) -> &mut Command {
    cmd
}

#[cfg(not(windows))]
pub(crate) fn is_executable_file(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).map(|m| m.permissions().mode() & 0o111 != 0).unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        true
    }
}

pub const STAGES: [&str; 3] = ["需求", "优化", "验收"];
pub const TABS: [&str; 5] = ["需求", "优化", "验收", "额度", "权益"];
pub const TAB_QUOTA: usize = 3;
pub const TAB_BENEFITS: usize = 4;
const LEGACY_STAGES: [&str; 3] = ["开始前", "进行时", "完成后"];
const BENEFITS_HEADER: &str = "权益";
pub const GEMINI_APP_URL: &str = "app://gemini";
pub const GEMINI_WEB_URL: &str = "https://gemini.google.com";

pub type R<T> = Result<T, String>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prompt {
    pub id: String,
    pub title: String,
    pub body: String,
    pub stage: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Benefit {
    pub id: &'static str,
    pub title: &'static str,
    pub badge: &'static str,
    pub desc: &'static str,
    pub url: &'static str,
}

/// 6 个独立权益入口直接内置在工具箱中，不参与外部同步
pub const BUILTIN_BENEFITS: [Benefit; 6] = [
    Benefit {
        id: "b01",
        title: "Google Flow",
        badge: "每日 50 分 + 每月 1000 分",
        desc: "已整合原 Whisk 混图，生图、音乐与 Veo 视频，首单刷新日额度",
        url: "https://flow.google",
    },
    Benefit {
        id: "b02",
        title: "Gemini App",
        badge: "独立 Pro 算力池",
        desc: "直接启动本地 Gemini 客户端，生图与深度研究不扣编码额度",
        url: GEMINI_APP_URL,
    },
    Benefit {
        id: "b03",
        title: "Google Search AI Mode",
        badge: "每日约 100 张生图",
        desc: "北京时间每日 15:00/16:00 重置，适合快速出图与搜索联动",
        url: "https://google.com/ai",
    },
    Benefit {
        id: "b04",
        title: "AI Studio",
        badge: "每日免费 API 配额",
        desc: "北京时间每日 15:00/16:00 重置，独立试验场与模型测试兜底",
        url: "https://aistudio.google.com",
    },
    Benefit {
        id: "b05",
        title: "Google Stitch",
        badge: "独立界面生成池",
        desc: "输入自然语言或参考图直接生成网页与移动端 UI 原型",
        url: "https://stitch.withgoogle.com",
    },
    Benefit {
        id: "b06",
        title: "Gemini Notebook",
        badge: "5 倍资料与音频额度",
        desc: "原 NotebookLM，支持 300+ 资料源长文档问答与播客音频解读",
        url: "https://notebook.google.com",
    },
];

/// 协议白名单：仅接受 `https://` 网页链接与内置受控标识 `app://gemini`
pub fn validate_benefit_url(raw: &str) -> R<String> {
    let url = raw.trim();
    if url.is_empty() || url.len() > 512 || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("权益链接格式无效".into());
    }
    if url == GEMINI_APP_URL {
        return Ok(url.to_owned());
    }
    if let Some(rest) = url.strip_prefix("https://") {
        let host = rest.split('/').next().unwrap_or("");
        if !host.is_empty() && host.contains('.') && !host.starts_with('.') && !host.ends_with('.') {
            return Ok(url.to_owned());
        }
    }
    Err("权益链接协议不在白名单内".into())
}

pub fn norm(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n").trim_matches(&['\u{feff}', '\n'][..]).to_owned()
}

pub fn parse(s: &str) -> R<Vec<Prompt>> {
    let mut prompts = Vec::new();
    let mut stage: Option<usize> = None;
    let mut current: Option<Prompt> = None;
    let mut body = Vec::new();
    let mut prompt_active = false;
    let mut skip_section = false;
    let mut seen = HashSet::new();

    for line in norm(s).lines() {
        if prompt_active {
            if line == "<!-- /prompt -->" {
                let mut p = current.take().ok_or("缺少标题")?;
                p.body = body.join("\n").trim_matches('\n').to_owned();
                body.clear();
                prompt_active = false;
                if p.body.trim().is_empty() {
                    return Err("提示词正文不能为空".into());
                }
                prompts.push(p);
            } else {
                body.push(line.to_owned());
            }
            continue;
        }
        if let Some(g) = line.strip_prefix("## ") {
            if let Some(i) = STAGES.iter().position(|&x| x == g).or_else(|| LEGACY_STAGES.iter().position(|&x| x == g)) {
                if current.is_some() { return Err("缺少正文".into()); }
                stage = Some(i);
                skip_section = false;
                continue;
            }
            if g.trim() == BENEFITS_HEADER {
                if current.is_some() { return Err("缺少正文".into()); }
                skip_section = true;
                continue;
            }
        }
        if skip_section {
            continue;
        }
        if let Some(head) = line.strip_prefix("### [") {
            let (id, title) = head.split_once("] ").ok_or("标题格式不正确")?;
            if current.is_some()
                || id.is_empty() || id.len() > 64
                || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                || !seen.insert(id.to_ascii_lowercase())
                || title.trim().is_empty()
            {
                return Err("标题或ID格式错误".into());
            }
            current = Some(Prompt { id: id.into(), title: title.trim().into(), body: String::new(), stage: stage.ok_or("缺少阶段")? });
            continue;
        }
        if line == "<!-- prompt -->" {
            if current.is_none() { return Err("缺少标题".into()); }
            prompt_active = true;
        } else if line == "<!-- /prompt -->" || line.starts_with("### ") {
            return Err("正文标记错误".into());
        }
    }

    if prompt_active || current.is_some() || prompts.is_empty() {
        return Err("词库为空或格式不完整".into());
    }
    Ok(prompts)
}

/// Shift + 左键剪贴板拼装纯函数，返回 `(最终写入文本, 是否发生了拼装)`
pub fn compose_clipboard(existing: Option<&str>, prompt_body: &str, shift: bool) -> (String, bool) {
    if shift {
        if let Some(raw) = existing {
            let trimmed = raw.replace("\r\n", "\n").replace('\r', "\n");
            let trimmed = trimmed.trim();
            if !trimmed.is_empty() && trimmed != prompt_body.trim() {
                return (format!("{trimmed}\n\n{prompt_body}"), true);
            }
        }
    }
    (prompt_body.to_owned(), false)
}

pub fn should_hide(ms: u64, in_capsule: bool, in_panel: bool, modal: bool) -> bool {
    ms >= 350 && !in_capsule && !in_panel && !modal
}

// Bottom-taskbar panels center on the capsule and float 10px above the work area.
pub fn flyout_position(cap: (i32, i32, i32, i32), work: (i32, i32, i32, i32), w: i32, h: i32) -> (i32, i32) {
    let (cl, ct, cr, cb) = cap;
    let (wl, wt, wr, wb) = work;
    let gap = 10;
    let x = (cl + (cr - cl - w) / 2).clamp(wl + gap, (wr - w - gap).max(wl + gap));
    let y = if ct >= wb { wb - h - gap } else if cb <= wt { wt + gap } else if ct - h - gap >= wt + gap { ct - h - gap } else { cb + gap };
    (x, y.clamp(wt + gap, (wb - h - gap).max(wt + gap)))
}

pub fn root() -> PathBuf {
    std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)).unwrap_or_else(|| PathBuf::from("."))
}

pub fn load(root: &Path) -> R<Vec<Prompt>> {
    let text = fs::read_to_string(root.join("PROMPTS.md")).map_err(|e| e.to_string())?;
    parse(&text)
}

pub fn accept_remote(root: &Path, text: &str) -> R<Vec<Prompt>> {
    let items = parse(text)?;
    atomic(&root.join("PROMPTS.md"), text)?;
    Ok(items)
}

pub fn atomic(p: &Path, contents: &str) -> R<()> {
    let tmp = p.with_extension(format!("{}.tmp", unique_id()));
    {
        let mut file = fs::File::create(&tmp).map_err(|e| e.to_string())?;
        file.write_all(contents.as_bytes()).map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
    }
    fs::rename(&tmp, p).map_err(|e| e.to_string())
}

pub fn unique_id() -> String {
    format!("{}-{}", std::process::id(), SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos())
}

const DEFAULT_REPO: &str = "HDC327/H-Cue";

pub fn repo_endpoint(repo: &str) -> R<String> {
    let valid = |v: &str| !v.is_empty() && v != "." && v != ".." && v.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    let (owner, name) = repo.trim().split_once('/').ok_or("source.txt 应为 owner/repo")?;
    if !valid(owner) || !valid(name) { return Err("source.txt 仓库格式无效".into()); }
    Ok(format!("repos/{owner}/{name}/contents/PROMPTS.md?ref=main"))
}

fn source(root: &Path) -> R<String> {
    let repo = match fs::read_to_string(root.join("source.txt")) {
        Ok(v) => v,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => DEFAULT_REPO.into(),
        Err(_) => return Err("source.txt 读取失败".into()),
    };
    repo_endpoint(&repo)
}

#[cfg(windows)]
fn gh_executable() -> PathBuf {
    std::env::var_os("ProgramFiles").map(PathBuf::from).map(|p| p.join("GitHub CLI").join("gh.exe")).filter(|p| p.is_file()).unwrap_or_else(|| "gh.exe".into())
}

#[cfg(not(windows))]
fn gh_executable() -> PathBuf {
    PathBuf::from("gh")
}

fn drain(mut stream: impl Read + Send + 'static) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || { let mut bytes = Vec::new(); let _ = stream.read_to_end(&mut bytes); bytes })
}

// Read-only raw Markdown; no token or local profile is included in the request body.
pub fn get_remote(root: &Path) -> R<String> {
    let endpoint = source(root)?;
    let mut cmd = Command::new(gh_executable());
    cmd.args(["api", "--method", "GET", "-H", "Accept: application/vnd.github.raw+json", &endpoint])
        .env("GH_PROMPT_DISABLED", "1").env("GH_NO_UPDATE_NOTIFIER", "1")
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    hide_console(&mut cmd);
    let mut child = cmd.spawn().map_err(|_| "请先安装 GitHub CLI".to_owned())?;
    let out = drain(child.stdout.take().ok_or("Git 无输出")?);
    let err = drain(child.stderr.take().ok_or("Git 无错误输出")?);
    let start = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().map_err(|_| "Git 进程状态失败")? { break s; }
        if start.elapsed() > Duration::from_secs(60) { let _ = child.kill(); let _ = child.wait(); return Err("Git 请求超时".into()); }
        thread::sleep(Duration::from_millis(30));
    };
    let text = out.join().map_err(|_| "Git 读取失败")?;
    let _ = err.join();
    if !status.success() { return Err("Git 读取失败，请检查仓库、网络或登录权限".into()); }
    String::from_utf8(text).map_err(|_| "Git 正文非 UTF-8".into())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoverMode { Normal, TopmostOverlay, Fullscreen }

pub fn cover_policy(visible: bool, covers_screen: bool, topmost: bool) -> CoverMode {
    if !visible || !covers_screen { CoverMode::Normal } else if topmost { CoverMode::TopmostOverlay } else { CoverMode::Fullscreen }
}

#[cfg(test)]
mod tests;

pub mod quota;
pub mod prewarm;
pub mod agy;
pub mod proxy;
#[cfg(windows)]
pub mod task;
pub mod usage;
