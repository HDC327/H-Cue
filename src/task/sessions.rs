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
    pub title: String,
}

pub fn valid(s: &str) -> bool {
    s.len() == 36
        && s.bytes()
            .enumerate()
            .all(|(i, b)| if matches!(i, 8 | 13 | 18 | 23) { b == b'-' } else { b.is_ascii_hexdigit() })
}

impl Session {
    pub fn bindable(&self) -> bool {
        matches!(self.state, LIMITED | "已中断" | "上轮失败" | "本轮已结束" | "空闲")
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
            if p.is_empty() { "未命名对话".into() } else { p }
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
    cwd.starts_with(std::env::temp_dir().join("hcue-wt"))
        || cwd.starts_with(root.join("prewarm-work"))
        || cwd
            .components()
            .any(|x| x.as_os_str().to_string_lossy().starts_with("hcue-check-"))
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
    let mut child = prewarm::spawn(
        &prewarm::executable()?,
        root,
        &["app-server", "--listen", "stdio://"],
    )?;
    let rx = prewarm::lines(&mut child)?;
    let mut input = child.0.stdin.take().ok_or("会话接口不可用")?;
    let mut n = 0;
    let mut call = |method: &str, params: Value| -> R<Value> {
        n += 1;
        if stop.load(Ordering::Acquire) {
            return Err("已取消".into());
        }
        writeln!(
            input,
            "{}",
            json!({"id":n,"method":method,"params":params})
        )
        .map_err(|_| "连接中断")?;
        let r = prewarm::reply(&rx, n, stop).map_err(|_| "无法读取会话状态")?;
        if n == 1 {
            writeln!(input, "{}", json!({"method":"initialized"})).map_err(|_| "连接中断")?;
        }
        Ok(r)
    };
    call(
        "initialize",
        json!({"clientInfo":{"name":"hcue_sessions","version":"1.3"}}),
    )?;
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
    let response = call("thread/list", args)?;
    let cutoff = prewarm::now().saturating_sub(SEVEN_DAYS);
    let mut out = Vec::new();
    for t in response["data"].as_array().ok_or("无会话索引")? {
        let Some(sid) = t["id"].as_str().filter(|s| valid(s)) else {
            continue;
        };
        let cwd = PathBuf::from(t["cwd"].as_str().unwrap_or(""));
        if !cwd.is_absolute()
            || t["ephemeral"] == true
            || !t["parentThreadId"].is_null()
            || id.is_some_and(|i| i != sid)
        {
            continue;
        }
        // Listing mode hides temporary/test worktrees and conversations older than 7 days.
        if id.is_none() {
            if is_internal_dir(&cwd, root) {
                continue;
            }
            let updated = t["updatedAt"].as_u64().unwrap_or(0);
            if updated > 0 && updated < cutoff {
                continue;
            }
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
            title: extract_codex_title(t),
        });
    }
    out.sort_by_key(|s| (match s.state {
        LIMITED => 0,
        "上轮失败" | "已中断" => 1,
        _ => 2,
    }, std::cmp::Reverse(s.at)));
    Ok(out)
}

pub(super) fn check(root: &Path, pool: usize, t: &Task, cwd: &Path, stop: &AtomicBool) -> R<()> {
    if !valid(&t.session) {
        return Err("请重新绑定对话".into());
    }
    let current = list(root, pool, Some(&t.session), None, stop)?
        .into_iter()
        .next()
        .ok_or("原对话未找到")?;
    verify(pool, t, cwd, &current)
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
    a == b || a.canonicalize().is_ok_and(|p| b.canonicalize().is_ok_and(|q| p == q))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_explicit_quota_on_closed_turn() {
        for (kind, expected) in [
            ("usageLimitExceeded", LIMITED),
            ("rateLimitExceeded", "上轮失败"),
            ("other", "上轮失败"),
        ] {
            let mut v = json!({"status":"failed","error":{"codexErrorInfo":kind},"completedAt":100});
            assert_eq!(state(&v), expected);
            v["completedAt"] = Value::Null;
            assert_eq!(state(&v), UNKNOWN);
        }
        assert_eq!(state(&json!({"status":"interrupted","completedAt":null})), UNKNOWN);
        assert_eq!(state(&json!({"status":"interrupted","completedAt":3})), "已中断");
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
