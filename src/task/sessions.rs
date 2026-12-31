//! Session discovery reads only turn headers. Never infer quota from inactivity.
use super::*;
use std::io::Write;

pub const LIMITED: &str = "额度中断";
pub const UNKNOWN: &str = "未确认结束";
const SEVEN_DAYS: u64 = 7 * 86_400;

#[derive(Clone, Debug, Default)]
pub struct Session {
    pub id: String,
    pub turn: String,
    pub cwd: PathBuf,
    pub at: u64,
    pub state: &'static str,
    pub modified: String,
    pub model: String,
    pub effort: String,
    pub title: String,
}

pub fn valid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

impl Session {
    pub fn bindable(&self) -> bool {
        matches!(
            self.state,
            LIMITED | "已中断" | "上轮失败" | "本轮已结束" | "空闲"
        )
    }
    pub fn project_name(&self) -> String {
        self.cwd
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string()
    }
    pub fn display_title(&self) -> String {
        if !self.title.is_empty() {
            self.title.clone()
        } else {
            let p = self.project_name();
            if p.is_empty() {
                "未命名对话".into()
            } else {
                p
            }
        }
    }
    pub fn public(&self) -> Value {
        json!({
            "session": self.id,
            "turn": self.turn,
            "state": self.state,
            "at": self.at,
            "modified": self.modified,
            "project": self.project_name(),
            "title": self.title,
        })
    }
}

fn state(turn: &Value) -> &'static str {
    match turn["status"].as_str() {
        Some("inProgress") => "执行中",
        _ if !turn["completedAt"].is_u64() => UNKNOWN,
        Some("failed") if turn["error"]["codexErrorInfo"] == "usageLimitExceeded" => LIMITED,
        Some("failed") => "上轮失败",
        Some("interrupted") => "已中断",
        Some("completed") => "本轮已结束",
        _ => UNKNOWN,
    }
}

fn clean_title(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let body = if trimmed.starts_with("# Files mentioned by the user:") {
        trimmed
            .lines()
            .skip_while(|l| {
                let s = l.trim();
                s.is_empty() || s.starts_with('#')
            })
            .collect::<Vec<_>>()
            .join(" ")
    } else {
        trimmed.to_string()
    };
    let collapsed = body.split_whitespace().collect::<Vec<_>>().join(" ");
    let collapsed = collapsed.trim_start_matches('\u{feff}').trim();
    collapsed.chars().take(80).collect()
}

fn extract_codex_title(t: &Value) -> String {
    for key in ["name", "preview"] {
        if let Some(s) = t[key].as_str() {
            let cleaned = clean_title(s);
            if !cleaned.is_empty() {
                return cleaned;
            }
        }
    }
    String::new()
}

pub(crate) fn is_internal_dir(cwd: &Path, root: &Path) -> bool {
    // TEMP may use an 8.3 user name. Resolve only known roots, not arbitrary
    // (possibly offline) session paths. The target worktree may already be gone.
    let normalized = |path: &Path| {
        let raw = path.to_string_lossy().replace('/', "\\");
        PathBuf::from(raw.trim_start_matches(r"\\?\").to_lowercase())
    };
    let dir = normalized(cwd);
    let temp = std::env::temp_dir();
    [
        (temp.as_path(), "hcue-wt"),
        (root, "prewarm-work"),
        (root, "prewarm-agy-work"),
    ]
    .iter()
    .any(|(base, name)| {
        dir.starts_with(normalized(base).join(name))
            || base
                .canonicalize()
                .is_ok_and(|p| dir.starts_with(normalized(&p).join(name)))
    }) || dir
        .components()
        .any(|c| c.as_os_str().to_string_lossy().starts_with("hcue-check-"))
}

pub(super) struct Client {
    _child: prewarm::OwnedChild,
    input: std::process::ChildStdin,
    rx: std::sync::mpsc::Receiver<String>,
    n: u64,
}
impl Client {
    pub fn open(root: &Path, stop: &AtomicBool, queue: bool) -> R<Self> {
        let mut child = prewarm::spawn(
            &prewarm::executable()?,
            root,
            &["app-server", "--listen", "stdio://"],
        )?;
        let rx = prewarm::lines(&mut child)?;
        let input = child.0.stdin.take().ok_or("会话接口不可用")?;
        let mut c = Self {
            _child: child,
            input,
            rx,
            n: 0,
        };
        c.call("initialize",json!({"clientInfo":{"name":"hcue_sessions","version":"1.3"},"capabilities":{"experimentalApi":queue}}),stop)?;
        writeln!(c.input, "{}", json!({"method":"initialized"})).map_err(|_| "连接中断")?;
        Ok(c)
    }
    pub fn call(&mut self, method: &str, params: Value, stop: &AtomicBool) -> R<Value> {
        if stop.load(Ordering::Acquire) {
            return Err("已取消".into());
        }
        self.n += 1;
        writeln!(
            self.input,
            "{}",
            json!({"id":self.n,"method":method,"params":params})
        )
        .map_err(|_| "连接中断")?;
        prewarm::reply(&self.rx, self.n, stop).map_err(|_| "无法读取会话状态".into())
    }
}

pub fn list(
    root: &Path,
    pool: usize,
    id: Option<&str>,
    filter: Option<&Path>,
    stop: &AtomicBool,
) -> R<Vec<Session>> {
    if pool != 0 {
        let data = agy::cli(
            &agy::executable()?,
            root,
            &["conversations", "list", "--sort", "age", "--limit", "0"],
            12,
            stop,
            false,
        )?;
        return Ok(data
            .lines()
            .rev()
            .filter_map(|line| {
                let mut it = line.split_whitespace();
                let uuid = it.next()?;
                if !valid(uuid) || id.is_some_and(|x| x != uuid) {
                    return None;
                }
                let date = it.find(|x| {
                    x.len() == 10
                        && x.as_bytes()[4] == b'-'
                        && x.bytes().all(|b| b == b'-' || b.is_ascii_digit())
                })?;
                let time = it.next()?;
                if time.len() != 5 || !time.bytes().all(|c| c.is_ascii_digit() || c == b':') {
                    return None;
                }
                let status = it.next()?;
                let title = clean_title(&it.collect::<Vec<_>>().join(" "));
                let modified = format!("{date} {time}");
                Some(Session {
                    id: uuid.into(),
                    turn: modified.clone(),
                    modified,
                    state: if status == "idle" { "空闲" } else { UNKNOWN },
                    title,
                    ..Session::default()
                })
            })
            .take(30)
            .collect());
    }
    let mut client = Client::open(root, stop, false)?;
    codex_list(root, id, filter, None, |m, v| client.call(m, v, stop))
}

// Rebinding is the sole listing operation allowed to see a managed worktree.
// Recheck its identity here, and again at confirmation in Scheduler::bind.
pub fn rebind_list(root: &Path, task: &Task, stop: &AtomicBool) -> R<Vec<Session>> {
    if task.status != Paused || task.summary != trace::NEED_BIND {
        return Err("任务已变化".into());
    }
    let dir = task.worktree_path.as_deref().unwrap_or(&task.repo_root);
    let mut client = Client::open(root, stop, false)?;
    codex_list(root, None, None, Some(dir), |m, v| client.call(m, v, stop))
}

fn codex_list(
    root: &Path,
    id: Option<&str>,
    filter: Option<&Path>,
    rebind: Option<&Path>,
    mut call: impl FnMut(&str, Value) -> R<Value>,
) -> R<Vec<Session>> {
    let mut args = json!({
        "currentAccountOnly": true,
        "sortKey": "updated_at",
        "limit": 40,
        "useStateDbOnly": true,
        "sourceKinds": ["cli", "exec", "vscode", "appServer"]
    });
    if let Some(id) = id {
        args["includedThreadIds"] = json!([id]);
    }
    if let Some(dir) = filter {
        args["cwd"] = json!(dir);
    }
    let cutoff = prewarm::now().saturating_sub(SEVEN_DAYS);
    let mut out = Vec::new();
    let mut cursors = std::collections::HashSet::new();
    let mut seen = std::collections::HashSet::new();
    'pages: loop {
        let response = call("thread/list", args.clone())?;
        for t in response["data"].as_array().ok_or("无会话索引")? {
            if id.is_none()
                && t["updatedAt"]
                    .as_u64()
                    .is_some_and(|at| at > 0 && at < cutoff)
            {
                break 'pages;
            }
            let Some(sid) = t["id"].as_str().filter(|s| valid(s)) else {
                continue;
            };
            let cwd = PathBuf::from(t["cwd"].as_str().unwrap_or(""));
            if !cwd.is_absolute()
                || t["ephemeral"] == true
                || !t["parentThreadId"].is_null()
                || id.is_some_and(|i| i != sid)
                || !seen.insert(sid.to_owned())
            {
                continue;
            }
            // Listing mode hides temporary/test worktrees and conversations older than 7 days.
            if let Some(only) = rebind {
                if !same(only, &cwd) {
                    continue;
                }
            } else if id.is_none() && is_internal_dir(&cwd, root) {
                continue;
            }
            let v = call(
                "thread/turns/list",
                json!({"threadId":sid,"limit":1,"itemsView":"notLoaded"}),
            )
            .unwrap_or_default();
            let turn = &v["data"][0];
            let key = turn["id"].as_str().filter(|x| valid(x)).unwrap_or("");
            let status = if key.is_empty() { UNKNOWN } else { state(turn) };
            let at = turn["completedAt"]
                .as_u64()
                .or_else(|| t["updatedAt"].as_u64())
                .unwrap_or(0);
            if id.is_none() && at > 0 && at < cutoff {
                continue;
            }
            out.push(Session {
                id: sid.into(),
                cwd,
                turn: key.to_owned(),
                state: status,
                at,
                modified: String::new(),
                model: t["model"].as_str().unwrap_or_default().into(),
                effort: t["reasoningEffort"].as_str().unwrap_or_default().into(),
                title: extract_codex_title(t),
            });
        }
        if id.is_some() {
            break;
        }
        let Some(next) = response["nextCursor"].as_str().filter(|s| !s.is_empty()) else {
            break;
        };
        if !cursors.insert(next.to_owned()) {
            return Err("会话分页游标重复".into());
        }
        args["cursor"] = json!(next);
    }
    out.sort_by_key(|s| {
        (
            match s.state {
                LIMITED => 0,
                "上轮失败" | "已中断" => 1,
                _ => 2,
            },
            std::cmp::Reverse(s.at),
        )
    });
    Ok(out)
}

pub(super) fn check(
    root: &Path,
    pool: usize,
    t: &Task,
    cwd: &Path,
    stop: &AtomicBool,
) -> R<Session> {
    if !valid(&t.session) {
        return Err("请重新绑定对话".into());
    }
    let current = list(root, pool, Some(&t.session), None, stop)?
        .into_iter()
        .next()
        .ok_or("原对话未找到")?;
    verify(pool, t, cwd, &current)?;
    Ok(current)
}

fn verify(pool: usize, t: &Task, cwd: &Path, s: &Session) -> R<()> {
    if s.id != t.session || (pool == 0 && !same(&s.cwd, cwd)) {
        return Err("会话目录已变化".into());
    }
    if !s.bindable() {
        return Err("对话状态待确认".into());
    }
    if s.turn != t.turn || (t.automatic && s.state != LIMITED) {
        return Err("原对话已有变化".into());
    }
    Ok(())
}

pub(super) fn same(a: &Path, b: &Path) -> bool {
    a == b
        || a.canonicalize()
            .is_ok_and(|p| b.canonicalize().is_ok_and(|q| p == q))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "Reads signed-in Codex thread headers only"]
    fn live_session_coverage() {
        let root = std::env::current_dir().unwrap();
        let stop = AtomicBool::new(false);
        let mut client = Client::open(&root, &stop, false).unwrap();
        let mut first = std::collections::HashSet::new();
        let mut pages = 0;
        let all = codex_list(&root, None, None, None, |method, params| {
            let result = client.call(method, params, &stop)?;
            if method == "thread/list" {
                pages += 1;
                if pages == 1 {
                    for item in result["data"].as_array().unwrap() {
                        first.insert(item["id"].as_str().unwrap().to_owned());
                    }
                }
            }
            Ok(result)
        })
        .unwrap();
        let internal = all
            .iter()
            .filter(|s| {
                s.cwd.components().any(|c| {
                    c.as_os_str()
                        .to_string_lossy()
                        .eq_ignore_ascii_case("hcue-wt")
                })
            })
            .count();
        let later = all
            .iter()
            .filter(|s| !first.contains(&s.id))
            .collect::<Vec<_>>();
        println!("pages={} visible={} visible_after_first_page={} limited={} limited_after_first_page={} worktree_leaks={}",pages,all.len(),later.len(),all.iter().filter(|s|s.state==LIMITED).count(),later.iter().filter(|s|s.state==LIMITED).count(),internal);
        assert_eq!(internal, 0);
        assert_eq!(
            all.len(),
            all.iter()
                .map(|s| &s.id)
                .collect::<std::collections::HashSet<_>>()
                .len()
        );
    }

    #[test]
    fn only_a_rebind_can_reach_its_own_worktree() {
        let root = std::env::current_dir().unwrap();
        let dir = std::env::temp_dir().join("hcue-wt").join("42");
        let run = |only: Option<&Path>| {
            codex_list(&root, None, None, only, |method, _| {
                let id = "00000000-0000-0000-0000-000000000001";
                Ok(if method == "thread/list" {
                    json!({"data":[{"cwd":dir,"id":id,"updatedAt":prewarm::now()}]})
                } else {
                    json!({"data":[{"id":id,"status":"completed","completedAt":prewarm::now()}]})
                })
            })
            .unwrap()
        };
        assert!(run(None).is_empty());
        assert!(run(Some(&root)).is_empty());
        assert_eq!(run(Some(&dir)).len(), 1);
    }

    #[test]
    fn follows_cursor_and_deduplicates_before_filtering() {
        let root = std::env::current_dir().unwrap();
        let id = "00000000-0000-0000-0000-000000000001";
        let now = prewarm::now();
        let mut pages = 0;
        let list=codex_list(&root,None,None,None,|m,v| {
            if m=="thread/list" {
                pages+=1;
                if pages==1{return Ok(json!({"data":[],"nextCursor":"p2"}))}
                assert_eq!(v["cursor"],"p2");
                let item=json!({"id":id,"cwd":root,"updatedAt":now});
                return Ok(json!({"data":[item,item,{"updatedAt":1}],"nextCursor":"p3"}))
            }
            Ok(json!({"data":[{"id":id,"completedAt":now,"status":"failed","error":{"codexErrorInfo":"usageLimitExceeded"}}]}))
        }).unwrap();
        assert_eq!(pages, 2);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].state, LIMITED);
    }

    #[test]
    fn internal_paths_normalize_aliases_even_after_cleanup() {
        let temp = std::env::temp_dir();
        let long = temp.canonicalize().unwrap();
        let dir = long.join("hcue-wt").join("deleted");
        assert!(is_internal_dir(&dir, &temp));
        assert!(is_internal_dir(&temp.join("HCUE-WT/42"), &temp));
        assert!(!is_internal_dir(&temp.join("hcue-wt-other/42"), &temp));
    }

    #[test]
    fn only_explicit_quota_on_closed_turn() {
        for (kind, expected) in [
            ("usageLimitExceeded", LIMITED),
            ("rateLimitExceeded", "上轮失败"),
            ("other", "上轮失败"),
        ] {
            let mut v =
                json!({"status":"failed","error":{"codexErrorInfo":kind},"completedAt":100});
            assert_eq!(state(&v), expected);
            v["completedAt"] = Value::Null;
            assert_eq!(state(&v), UNKNOWN);
        }
        assert_eq!(
            state(&json!({"status":"interrupted","completedAt":null})),
            UNKNOWN
        );
        assert_eq!(
            state(&json!({"status":"interrupted","completedAt":3})),
            "已中断"
        );
    }

    #[test]
    fn manual_progress_invalidates_old_dispatch() {
        let mut t = super::super::tests::example("1");
        t.automatic = true;
        t.turn = "old".into();
        let mut s = Session {
            cwd: t.repo_root.clone(),
            state: LIMITED,
            turn: "old".into(),
            ..Session::default()
        };
        assert!(verify(0, &t, &t.repo_root, &s).is_ok());
        s.turn = "new".into();
        assert!(verify(0, &t, &t.repo_root, &s).is_err());
    }

    #[test]
    fn extracts_codex_title_prefers_name_and_cleans_clipboard_header() {
        assert_eq!(
            extract_codex_title(&json!({"name": "福州岗位抓取\n测试", "preview": "ignored"})),
            "福州岗位抓取 测试"
        );
        assert_eq!(
            extract_codex_title(&json!({
                "name": null,
                "preview": "# Files mentioned by the user:\n\n## clip.png: C:/temp/a.png\n帮我检查续跑状态"
            })),
            "帮我检查续跑状态"
        );
    }
}
