use crate::{
    format_local_hm, format_local_hms, format_local_weekday_reset, install_signal_handlers,
    signal_stopped,
};
use promptbox_rust::{
    agy, atomic, prewarm, proxy,
    quota::{self, ProviderId, ProviderQuota, QuotaSnapshot},
};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::Duration,
};

const UI_HTML: &str = include_str!("ui.html");
const MAX_LOGS: usize = 10;
const PATROL_INTERVAL_SECS: u64 = 1800;

#[derive(Clone, Debug)]
struct LogEvent {
    ts: u64,
    kind: String, // "check" | "warm" | "warn" | "error" | "info"
    pool: String, // "codex" | "gemini" | "claude" | "system"
    title: String,
    detail: String,
}

impl LogEvent {
    fn to_json(&self) -> Value {
        json!({
            "ts": self.ts,
            "time": format_local_hms(self.ts),
            "kind": self.kind,
            "pool": self.pool,
            "title": self.title,
            "detail": self.detail,
        })
    }

    fn from_json(line: &str) -> Option<Self> {
        let v: Value = serde_json::from_str(line).ok()?;
        Some(Self {
            ts: v["ts"].as_u64()?,
            kind: v["kind"].as_str()?.to_owned(),
            pool: v["pool"].as_str().unwrap_or("system").to_owned(),
            title: v["title"].as_str()?.to_owned(),
            detail: v["detail"].as_str().unwrap_or("").to_owned(),
        })
    }
}

struct UiState {
    root: PathBuf,
    readonly: bool,
    embed: bool,
    quota: QuotaSnapshot,
    warm_enabled: [bool; 3],
    refreshing: bool,
    last_check_at: Option<u64>,
    next_check_at: Option<u64>,
    consecutive_errors: u8,
    proxy_alert: Option<(String, String)>,
    logs: VecDeque<LogEvent>,
}

impl UiState {
    fn load(root: &Path, readonly: bool, embed: bool) -> Self {
        let quota = QuotaSnapshot::load(root);
        let codex_on = prewarm::enabled(root);
        let agy_mask = agy::enabled(root);
        let warm_enabled = [codex_on, agy_mask & 1 != 0, agy_mask & 2 != 0];
        let logs = load_logs(root);
        let last_check_at = (quota.updated_at > 0).then_some(quota.updated_at);
        Self {
            root: root.to_path_buf(),
            readonly,
            embed,
            quota,
            warm_enabled,
            refreshing: false,
            last_check_at,
            next_check_at: None,
            consecutive_errors: 0,
            proxy_alert: None,
            logs,
        }
    }

    fn push_log(&mut self, kind: &str, pool: &str, title: impl Into<String>, detail: impl Into<String>) {
        let ev = LogEvent {
            ts: prewarm::now(),
            kind: kind.into(),
            pool: pool.into(),
            title: title.into(),
            detail: detail.into(),
        };
        self.logs.push_front(ev);
        while self.logs.len() > MAX_LOGS {
            self.logs.pop_back();
        }
        save_logs(&self.root, &self.logs);
    }

    fn save_switches(&self) {
        let _ = prewarm::save_enabled(&self.root, self.warm_enabled[0]);
        let mask = (if self.warm_enabled[1] { 1 } else { 0 })
            | (if self.warm_enabled[2] { 2 } else { 0 });
        let _ = agy::save_enabled(&self.root, mask);
    }

    fn to_api_json(&self) -> Value {
        let now = prewarm::now();
        let capsule = quota::compute_capsule_state(&self.quota.providers, self.warm_enabled, false);
        let enabled_count = self.warm_enabled.iter().filter(|&&b| b).count();
        let error_count = self
            .quota
            .providers
            .iter()
            .filter(|p| p.error.is_some())
            .count();

        let (status_level, status_headline, status_subtext) =
            if let Some((ref label, ref detail)) = self.proxy_alert {
                (
                    if error_count >= 3 { "error" } else { "warn" },
                    label.clone(),
                    detail.clone(),
                )
            } else if self.refreshing && self.last_check_at.is_none() {
                (
                    "ok",
                    "正在首次检查三家额度…".to_string(),
                    "仅执行只读查询，不会发送任何预热请求".to_string(),
                )
            } else if error_count == 3 {
                (
                    "error",
                    "三家额度暂时都查不到".to_string(),
                    "请检查 CLI 登录状态或本地代理，系统会自动重试".to_string(),
                )
            } else if error_count > 0 {
                (
                    "warn",
                    format!("巡检运行中 · 有 {error_count} 家读取异常"),
                    "其余额度正常更新，异常项会在下次巡检自动重试".to_string(),
                )
            } else if self.readonly {
                (
                    "ok",
                    "自动巡检运行正常（只读演示）".to_string(),
                    format!(
                        "已开启 {enabled_count}/3 个预热开关 · 演示模式只查额度，不消耗 token"
                    ),
                )
            } else if enabled_count == 0 {
                (
                    "idle",
                    "自动预热已全部关闭".to_string(),
                    "额度仍在定时更新；需要自动预热时，去额度页打开对应开关即可".to_string(),
                )
            } else {
                (
                    "ok",
                    "自动预热运行正常".to_string(),
                    format!("正在守护 {enabled_count} 个额度池，满血未激活时会自动轻触预热"),
                )
            };

        let providers: Vec<Value> = ProviderId::ALL
            .iter()
            .enumerate()
            .map(|(i, id)| {
                let p = &self.quota.providers[i];
                let warm_on = self.warm_enabled[i];
                let dot_hex = format!("#{:06X}", quota::provider_dot_color(p, warm_on));
                let warm_hint = if p.error.is_some() {
                    p.error.clone().unwrap_or_else(|| "查询失败".into())
                } else if p.refilled {
                    "刚回血".into()
                } else if let Some(q) = p.quota {
                    if !warm_on {
                        "预热已关".into()
                    } else if q.week_pct == 0 {
                        "本周已用尽".into()
                    } else if q.five_pct < 100 {
                        "已在使用中".into()
                    } else if self.readonly {
                        "满血待预热".into()
                    } else {
                        "自动守护中".into()
                    }
                } else {
                    String::new()
                };

                let quota_val = p.quota.map(|q| {
                    let low = quota::is_low_pool(&q);
                    let t_left = quota::week_time_left_pct(q.week_reset, now);
                    let fast = quota::is_pace_fast(q.week_pct, t_left);
                    json!({
                        "five_pct": q.five_pct,
                        "five_reset": q.five_reset,
                        "five_text": quota::format_five_countdown(q.five_pct, q.five_reset, now),
                        "week_pct": q.week_pct,
                        "week_reset": q.week_reset,
                        "week_day": q.week_reset.map(format_local_weekday_reset).unwrap_or_else(|| "本周重置".into()),
                        "week_time_left_pct": t_left,
                        "pace_fast": fast,
                        "low": low,
                    })
                });

                json!({
                    "index": i,
                    "key": id.key(),
                    "name": id.name(),
                    "warm_enabled": warm_on,
                    "dot_color": dot_hex,
                    "warm_hint": warm_hint,
                    "refilled": p.refilled,
                    "error": p.error,
                    "quota": quota_val,
                })
            })
            .collect();

        let logs: Vec<Value> = self.logs.iter().map(LogEvent::to_json).collect();

        json!({
            "mode": if self.readonly { "readonly" } else { "live" },
            "embedded": self.embed,
            "now": now,
            "refreshing": self.refreshing,
            "freshness": self.quota.freshness_label(now),
            "capsule_color": format!("#{:06X}", capsule.color()),
            "proxy_alert": self.proxy_alert.as_ref().map(|(label, detail)| json!({
                "label": label,
                "detail": detail,
            })),
            "status": {
                "level": status_level,
                "headline": status_headline,
                "subtext": status_subtext,
            },
            "last_check_at": self.last_check_at,
            "last_check_hm": self.last_check_at.map(format_local_hms),
            "next_check_at": self.next_check_at,
            "next_check_hm": self.next_check_at.map(format_local_hm),
            "providers": providers,
            "logs": logs,
        })
    }
}

fn load_logs(root: &Path) -> VecDeque<LogEvent> {
    let mut out = VecDeque::new();
    let Ok(raw) = fs::read_to_string(root.join("prewarm-events.jsonl")) else {
        return out;
    };
    for line in raw.lines() {
        if let Some(ev) = LogEvent::from_json(line) {
            out.push_back(ev);
        }
    }
    while out.len() > MAX_LOGS {
        out.pop_back();
    }
    out
}

fn save_logs(root: &Path, logs: &VecDeque<LogEvent>) {
    let mut buf = String::new();
    for ev in logs {
        buf.push_str(&ev.to_json().to_string());
        buf.push('\n');
    }
    let _ = atomic(&root.join("prewarm-events.jsonl"), &buf);
}

fn describe_quota_line(q: ProviderQuota, now: u64, warm_on: bool, readonly: bool) -> String {
    let five_desc = quota::format_five_countdown(q.five_pct, q.five_reset, now);
    let tail = if !warm_on {
        " · 预热已关"
    } else if q.five_pct < 100 {
        " · 已有消耗，等回满再看"
    } else if q.week_pct == 0 {
        " · 本周已用尽，不预热"
    } else if readonly {
        " · 只读演示，未发预热"
    } else {
        ""
    };
    format!("5小时剩 {}%（{}）· 本周剩 {}%{}", q.five_pct, five_desc, q.week_pct, tail)
}

fn trigger_patrol(
    state: Arc<Mutex<UiState>>,
    stop: Arc<AtomicBool>,
    manual: bool,
    allow_live_ping: bool,
) {
    let (root, readonly, warm_flags) = {
        let mut st = state.lock().unwrap();
        if st.refreshing {
            return;
        }
        st.refreshing = true;
        (st.root.clone(), st.readonly, st.warm_enabled)
    };

    let do_live = !readonly && allow_live_ping;

    thread::spawn(move || {
        let root_c = root.clone();
        let stop_c = stop.clone();
        let codex_live = do_live && warm_flags[0];
        let h_codex = thread::spawn(move || -> Result<(ProviderQuota, Option<u64>, bool), String> {
            if codex_live {
                let o = prewarm::run(&root_c, &stop_c)?;
                Ok((o.to_provider_quota(), Some(o.due), o.sent))
            } else {
                let q = prewarm::query_snapshot(&root_c, &stop_c)?;
                Ok((q, None, false))
            }
        });

        let root_a = root.clone();
        let stop_a = stop.clone();
        let agy_mask = (if warm_flags[1] { 1 } else { 0 }) | (if warm_flags[2] { 2 } else { 0 });
        let agy_live = do_live && agy_mask != 0;
        let h_agy = thread::spawn(move || -> [Result<(ProviderQuota, Option<u64>, bool), String>; 2] {
            if agy_live {
                let mut out: [Result<(ProviderQuota, Option<u64>, bool), String>; 2] = [
                    Err("未查询".into()),
                    Err("未查询".into()),
                ];
                let live_res = agy::run(&root_a, agy_mask, &stop_a);
                for (i, r) in live_res {
                    out[i] = r.map(|o| (o.to_provider_quota(), Some(o.due), o.receipt.is_some()));
                }
                // 对于未开启预热的那一侧，仍然只读查额度，保持看板完整
                if agy_mask != 3 {
                    if let Ok(ro) = agy::query_snapshot(&root_a, &stop_a) {
                        for i in 0..2 {
                            if agy_mask & (1 << i) == 0 {
                                out[i] = ro[i]
                                    .map(|q| (q, None, false))
                                    .ok_or_else(|| "AGY 未返回此额度池".into());
                            }
                        }
                    }
                }
                out
            } else {
                match agy::query_snapshot(&root_a, &stop_a) {
                    Ok(pools) => [
                        pools[0]
                            .map(|q| (q, None, false))
                            .ok_or_else(|| "AGY 未返回 Gemini 额度".into()),
                        pools[1]
                            .map(|q| (q, None, false))
                            .ok_or_else(|| "AGY 未返回 Claude 额度".into()),
                    ],
                    Err(e) => [Err(e.clone()), Err(e)],
                }
            }
        });

        let codex_res = h_codex.join().unwrap_or_else(|_| Err("Codex 查询线程异常".into()));
        let agy_res = h_agy.join().unwrap_or_else(|_| {
            [
                Err("AGY 查询线程异常".into()),
                Err("AGY 查询线程异常".into()),
            ]
        });

        let now = prewarm::now();
        let mut st = state.lock().unwrap();
        let mut earliest_due: Option<u64> = None;
        let mut all_err = true;

        let results: [Result<(ProviderQuota, Option<u64>, bool), String>; 3] =
            [codex_res, agy_res[0].clone(), agy_res[1].clone()];

        let trigger_tag = if manual { "手动刷新" } else { "定时巡检" };
        let mut ok_summaries = Vec::new();
        let mut net_failures: Vec<usize> = Vec::new();
        let mut err_count = 0usize;

        for (i, res) in results.into_iter().enumerate() {
            let id = ProviderId::ALL[i];
            let warm_on = st.warm_enabled[i];
            match res {
                Ok((q, due, sent)) => {
                    all_err = false;
                    st.quota.providers[i].apply_quota(q, now);
                    if let Some(d) = due {
                        earliest_due = Some(earliest_due.map_or(d, |e| e.min(d)));
                    }
                    if sent {
                        st.push_log(
                            "warm",
                            id.key(),
                            format!("{} 已自动预热", id.name()),
                            "5小时窗口刚满血，已轻触激活，5小时倒计时已启动",
                        );
                    } else {
                        ok_summaries.push(format!(
                            "{} 5h剩{}% / 周剩{}%",
                            id.name(),
                            q.five_pct,
                            q.week_pct
                        ));
                    }
                    if manual {
                        let detail = describe_quota_line(q, now, warm_on, st.readonly);
                        st.push_log(
                            "check",
                            id.key(),
                            format!("{} 额度已更新", id.name()),
                            detail,
                        );
                    }
                }
                Err(raw_err) => {
                    err_count += 1;
                    st.quota.providers[i].apply_error(&raw_err, now);
                    let plain = quota::plain_error_reason(&raw_err);
                    if !matches!(plain, "未安装 CLI" | "未登录" | "登录已过期") {
                        net_failures.push(i);
                    } else {
                        st.push_log(
                            "error",
                            id.key(),
                            format!("{} 巡检异常（{}）", id.name(), plain),
                            "请检查本机 CLI 安装与登录状态，稍后会自动重试",
                        );
                    }
                }
            }
        }

        // Proxy diagnostics only when there are network/timeout/connection failures.
        if !net_failures.is_empty() {
            let pstat = proxy::detect();
            match pstat {
                proxy::ProxyStatus::Unreachable { ref addr } => {
                    let detail = format!("系统代理 {addr} 未连通，请检查代理软件是否已启动");
                    for &i in &net_failures {
                        st.quota.providers[i].error = Some("代理未连接".into());
                        let id = ProviderId::ALL[i];
                        st.push_log(
                            "error",
                            id.key(),
                            format!("{} 无法连接（代理未连接）", id.name()),
                            detail.clone(),
                        );
                    }
                    st.proxy_alert = Some(("代理未连接".into(), detail));
                }
                proxy::ProxyStatus::EnvOnly { ref url, reachable: false } => {
                    let detail = format!("代理 {url} 未连通，请检查代理软件是否已启动");
                    for &i in &net_failures {
                        st.quota.providers[i].error = Some("代理未连接".into());
                        let id = ProviderId::ALL[i];
                        st.push_log(
                            "error",
                            id.key(),
                            format!("{} 无法连接（代理未连接）", id.name()),
                            detail.clone(),
                        );
                    }
                    st.proxy_alert = Some(("代理未连接".into(), detail));
                }
                proxy::ProxyStatus::None if err_count == 3 => {
                    let detail = "未检测到系统代理，连接 Codex / AGY 通常需要先开启代理".to_string();
                    for &i in &net_failures {
                        st.quota.providers[i].error = Some("可能未开代理".into());
                    }
                    st.push_log(
                        "error",
                        "system",
                        "三家均无法连接（可能未开代理）",
                        detail.clone(),
                    );
                    st.proxy_alert = Some(("可能未开代理".into(), detail));
                }
                proxy::ProxyStatus::Active { ref addr, .. } if err_count == 3 => {
                    let detail = format!("本地代理 {addr} 已连通，但无法访问上游服务，请检查代理节点或网络");
                    st.push_log(
                        "error",
                        "system",
                        "三家均无法连接（代理节点异常）",
                        detail.clone(),
                    );
                    st.proxy_alert = Some(("代理节点异常".into(), detail));
                }
                _ => {
                    for &i in &net_failures {
                        let id = ProviderId::ALL[i];
                        let plain = st.quota.providers[i]
                            .error
                            .clone()
                            .unwrap_or_else(|| "查询失败".into());
                        st.push_log(
                            "error",
                            id.key(),
                            format!("{} 巡检异常（{}）", id.name(), plain),
                            "稍后会自动重试，请确认 CLI 已登录且代理连接正常",
                        );
                    }
                    st.proxy_alert = None;
                }
            }
        } else if err_count == 0 {
            st.proxy_alert = None;
        } else {
            st.proxy_alert = None;
        }

        if !manual && !ok_summaries.is_empty() {
            let suffix = if st.readonly {
                " · 只读演示，未发预热"
            } else {
                ""
            };
            st.push_log(
                "check",
                "system",
                format!("{trigger_tag}正常"),
                format!("{}{suffix}", ok_summaries.join(" · ")),
            );
        }

        st.quota.updated_at = now;
        let _ = st.quota.save(&st.root);
        st.last_check_at = Some(now);
        st.refreshing = false;

        if all_err {
            st.consecutive_errors = st.consecutive_errors.saturating_add(1);
            let retry = prewarm::retry_delay(st.consecutive_errors).unwrap_or(PATROL_INTERVAL_SECS);
            st.next_check_at = Some(now.saturating_add(retry));
        } else {
            st.consecutive_errors = 0;
            let default_next = now.saturating_add(PATROL_INTERVAL_SECS);
            let next_reset = st.quota.next_reset_after(now);
            let planned = [Some(default_next), earliest_due, next_reset]
                .into_iter()
                .flatten()
                .filter(|&t| t > now)
                .min()
                .unwrap_or(default_next);
            st.next_check_at = Some(planned.max(now.saturating_add(10)));
        }
    });
}

fn write_response(stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) {
    let header = format!(
        "HTTP/1.1 {status}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-store\r\n\
         Connection: close\r\n\
         \r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

struct HttpRequest {
    method: String,
    path: String,
    query: String,
    token_header: Option<String>,
    body: String,
}

fn read_http_request(stream: &mut TcpStream) -> Option<HttpRequest> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let mut buf = Vec::with_capacity(2048);
    let mut tmp = [0u8; 1024];
    let mut header_end = None;
    let mut content_len = 0usize;

    loop {
        let n = match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => break,
        };
        buf.extend_from_slice(&tmp[..n]);
        if buf.len() > 64 * 1024 {
            return None;
        }
        if header_end.is_none() {
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = Some(pos + 4);
                let head_str = String::from_utf8_lossy(&buf[..pos]);
                for line in head_str.lines().skip(1) {
                    if let Some((k, v)) = line.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
            }
        }
        if let Some(end) = header_end {
            if buf.len() >= end + content_len {
                break;
            }
        }
    }

    let end = header_end?;
    let head = String::from_utf8_lossy(&buf[..end]).to_string();
    let mut lines = head.lines();
    let first = lines.next()?;
    let mut token_header = None;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("x-hcue-token") {
                token_header = Some(v.trim().to_owned());
            }
        }
    }
    let mut parts = first.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next().unwrap_or("/");
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target.to_string(), String::new()),
    };
    let body_end = (end + content_len).min(buf.len());
    let body = String::from_utf8_lossy(&buf[end..body_end]).to_string();
    Some(HttpRequest {
        method,
        path,
        query,
        token_header,
        body,
    })
}

fn query_param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return Some(v);
            }
        }
    }
    None
}

fn check_auth(req: &HttpRequest, expected: Option<&str>) -> bool {
    let Some(exp) = expected else {
        return true;
    };
    if req.token_header.as_deref() == Some(exp) {
        return true;
    }
    query_param(&req.query, "token") == Some(exp)
}

fn handle_client(
    mut stream: TcpStream,
    state: Arc<Mutex<UiState>>,
    stop: Arc<AtomicBool>,
    token: Option<Arc<str>>,
) {
    let Some(req) = read_http_request(&mut stream) else {
        return;
    };
    let expected = token.as_deref();

    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/") | ("GET", "/index.html") => {
            if !check_auth(&req, expected) {
                write_response(&mut stream, "403 Forbidden", "text/plain; charset=utf-8", b"Forbidden");
                return;
            }
            write_response(&mut stream, "200 OK", "text/html; charset=utf-8", UI_HTML.as_bytes());
        }
        ("GET", "/api/state") => {
            if !check_auth(&req, expected) {
                write_response(&mut stream, "403 Forbidden", "application/json; charset=utf-8", br#"{"error":"forbidden"}"#);
                return;
            }
            let payload = state.lock().unwrap().to_api_json().to_string();
            write_response(
                &mut stream,
                "200 OK",
                "application/json; charset=utf-8",
                payload.as_bytes(),
            );
        }
        ("POST", "/api/refresh") => {
            if !check_auth(&req, expected) {
                write_response(&mut stream, "403 Forbidden", "application/json; charset=utf-8", br#"{"error":"forbidden"}"#);
                return;
            }
            trigger_patrol(state.clone(), stop.clone(), true, false);
            let payload = state.lock().unwrap().to_api_json().to_string();
            write_response(
                &mut stream,
                "200 OK",
                "application/json; charset=utf-8",
                payload.as_bytes(),
            );
        }
        ("POST", "/api/ack-refill") => {
            if !check_auth(&req, expected) {
                write_response(&mut stream, "403 Forbidden", "application/json; charset=utf-8", br#"{"error":"forbidden"}"#);
                return;
            }
            let mut st = state.lock().unwrap();
            if st.quota.clear_refilled() {
                let _ = st.quota.save(&st.root);
            }
            let payload = st.to_api_json().to_string();
            write_response(
                &mut stream,
                "200 OK",
                "application/json; charset=utf-8",
                payload.as_bytes(),
            );
        }
        ("POST", "/api/toggle") => {
            if !check_auth(&req, expected) {
                write_response(&mut stream, "403 Forbidden", "application/json; charset=utf-8", br#"{"error":"forbidden"}"#);
                return;
            }
            let pool_key = serde_json::from_str::<Value>(&req.body)
                .ok()
                .and_then(|v| v["pool"].as_str().map(str::to_owned));
            let idx = match pool_key.as_deref() {
                Some("codex") => Some(0),
                Some("gemini") => Some(1),
                Some("claude") => Some(2),
                _ => None,
            };
            if let Some(i) = idx {
                let mut st = state.lock().unwrap();
                st.warm_enabled[i] = !st.warm_enabled[i];
                let on = st.warm_enabled[i];
                st.save_switches();
                let name = ProviderId::ALL[i].name();
                let detail = if st.readonly {
                    if on {
                        "开关已保存；当前为只读演示模式，不会发送真实预热请求"
                    } else {
                        "已暂停该额度池的自动预热计划"
                    }
                } else if on {
                    "满血且未激活时将自动轻触预热"
                } else {
                    "已关闭自动预热，仅保留额度查看"
                };
                st.push_log(
                    "info",
                    ProviderId::ALL[i].key(),
                    format!("已{} {} 自动预热", if on { "开启" } else { "关闭" }, name),
                    detail,
                );
                if on && !st.readonly && !st.refreshing {
                    st.next_check_at = Some(prewarm::now().saturating_add(2));
                }
                let payload = st.to_api_json().to_string();
                write_response(
                    &mut stream,
                    "200 OK",
                    "application/json; charset=utf-8",
                    payload.as_bytes(),
                );
            } else {
                write_response(
                    &mut stream,
                    "400 Bad Request",
                    "application/json; charset=utf-8",
                    br#"{"error":"invalid pool"}"#,
                );
            }
        }
        _ => {
            write_response(&mut stream, "404 Not Found", "text/plain; charset=utf-8", b"Not Found");
        }
    }
}

pub fn serve(
    data_dir: &Path,
    port: u16,
    readonly: bool,
    auto_open: bool,
    token: Option<String>,
    embed: bool,
) -> i32 {
    let _lock = match crate::acquire_lock(data_dir, "hcue-prewarm.lock") {
        Ok(l) => l,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    install_signal_handlers();

    let addr = format!("127.0.0.1:{port}");
    let listener = match TcpListener::bind(&addr) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("无法监听 {addr}：{e}");
            return 1;
        }
    };
    let actual_port = listener.local_addr().map(|a| a.port()).unwrap_or(port);
    let _ = listener.set_nonblocking(true);

    let state = Arc::new(Mutex::new(UiState::load(data_dir, readonly, embed)));
    {
        let mut st = state.lock().unwrap();
        st.push_log(
            "info",
            "system",
            if readonly {
                "自动预热面板已启动（只读演示）"
            } else {
                "自动预热面板已启动"
            },
            if readonly {
                "只查三家真实额度并记录巡检状态，绝不发送真实预热请求"
            } else {
                "将按 30 分钟节奏自动巡检三家额度，并守护已开启的预热池"
            },
        );
    }

    let stop = Arc::new(AtomicBool::new(false));
    // 启动后立即执行一次巡检：开关关闭的池只读查询，开关打开的池（仅 live 模式）按防重规则评估
    trigger_patrol(state.clone(), stop.clone(), false, !readonly);

    // 后台定时巡检线程
    let patrol_state = state.clone();
    let patrol_stop = stop.clone();
    let patrol_handle = thread::spawn(move || {
        while !patrol_stop.load(Ordering::Acquire) && !signal_stopped() {
            thread::sleep(Duration::from_millis(500));
            let due = {
                let st = patrol_state.lock().unwrap();
                if st.refreshing {
                    None
                } else {
                    st.next_check_at
                }
            };
            if let Some(t) = due {
                if prewarm::now() >= t {
                    trigger_patrol(patrol_state.clone(), patrol_stop.clone(), false, !readonly);
                }
            }
        }
    });

    let url = format!("http://127.0.0.1:{actual_port}");
    println!("HCUE_READY {url}");
    let _ = std::io::stdout().flush();
    println!(
        "H-Cue 自动预热 UI 已启动：{url}（模式：{}，数据目录：{}）",
        if readonly { "只读演示" } else { "自动预热" },
        data_dir.display()
    );
    let _ = std::io::stdout().flush();

    if auto_open && !embed {
        #[cfg(target_os = "macos")]
        let _ = Command::new("open").arg(&url).spawn();
    }

    let token_arc: Option<Arc<str>> = token.map(Arc::from);
    while !signal_stopped() {
        match listener.accept() {
            Ok((stream, _)) => {
                let st = state.clone();
                let sp = stop.clone();
                let tk = token_arc.clone();
                thread::spawn(move || handle_client(stream, st, sp, tk));
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(60));
            }
            Err(_) => {
                thread::sleep(Duration::from_millis(120));
            }
        }
    }

    stop.store(true, Ordering::Release);
    let _ = patrol_handle.join();
    0
}
