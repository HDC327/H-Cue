mod ui;

use promptbox_rust::{agy, prewarm, quota};
use std::{
    env, fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::Duration,
};

#[cfg(unix)]
static SIGNAL_STOP: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
extern "C" {
    fn flock(fd: i32, operation: i32) -> i32;
    fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
    fn localtime_r(timep: *const i64, result: *mut Tm) -> *mut Tm;
}

#[cfg(unix)]
#[repr(C)]
#[derive(Default)]
struct Tm {
    tm_sec: i32,
    tm_min: i32,
    tm_hour: i32,
    tm_mday: i32,
    tm_mon: i32,
    tm_year: i32,
    tm_wday: i32,
    tm_yday: i32,
    tm_isdst: i32,
    tm_gmtoff: isize,
    tm_zone: *const i8,
}

#[cfg(unix)]
extern "C" fn handle_signal(_: i32) {
    SIGNAL_STOP.store(true, Ordering::Release);
}

#[cfg(unix)]
pub(crate) fn install_signal_handlers() {
    unsafe {
        // SIGINT = 2, SIGTERM = 15 on macOS / Linux
        signal(2, handle_signal);
        signal(15, handle_signal);
    }
}

#[cfg(not(unix))]
pub(crate) fn install_signal_handlers() {}

pub(crate) fn signal_stopped() -> bool {
    #[cfg(unix)]
    {
        SIGNAL_STOP.load(Ordering::Acquire)
    }
    #[cfg(not(unix))]
    {
        false
    }
}

pub(crate) fn format_local_hms(ts: u64) -> String {
    #[cfg(unix)]
    unsafe {
        let t = ts as i64;
        let mut tm = Tm::default();
        if !localtime_r(&t, &mut tm).is_null() {
            return format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec);
        }
    }
    let s = ts % 86400;
    format!("{:02}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
}

pub(crate) fn format_local_hm(ts: u64) -> String {
    #[cfg(unix)]
    unsafe {
        let t = ts as i64;
        let mut tm = Tm::default();
        if !localtime_r(&t, &mut tm).is_null() {
            return format!("{:02}:{:02}", tm.tm_hour, tm.tm_min);
        }
    }
    let s = ts % 86400;
    format!("{:02}:{:02}", s / 3600, (s % 3600) / 60)
}

pub(crate) fn format_local_weekday_reset(ts: u64) -> String {
    #[cfg(unix)]
    unsafe {
        let t = ts as i64;
        let mut tm = Tm::default();
        if !localtime_r(&t, &mut tm).is_null() {
            let day = match tm.tm_wday {
                0 => "周日",
                1 => "周一",
                2 => "周二",
                3 => "周三",
                4 => "周四",
                5 => "周五",
                6 => "周六",
                _ => "本周",
            };
            return format!("{day}重置");
        }
    }
    "本周重置".into()
}

pub(crate) fn default_data_dir() -> PathBuf {
    if let Some(dir) = env::var_os("HCUE_DATA_DIR") {
        let p = PathBuf::from(dir);
        if !p.as_os_str().is_empty() {
            return p;
        }
    }
    if let Some(home) = env::var_os("HOME") {
        return PathBuf::from(home).join(".h-cue-prewarm");
    }
    PathBuf::from(".h-cue-prewarm")
}

pub(crate) struct InstanceLock {
    _file: fs::File,
}

pub(crate) fn acquire_lock(data_dir: &Path, name: &str) -> Result<InstanceLock, String> {
    fs::create_dir_all(data_dir).map_err(|e| format!("无法创建数据目录 {}: {e}", data_dir.display()))?;
    let lock_path = data_dir.join(name);
    let file = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(&lock_path)
        .map_err(|e| format!("无法打开锁文件 {}: {e}", lock_path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        const LOCK_EX: i32 = 2;
        const LOCK_NB: i32 = 4;
        let rc = unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) };
        if rc != 0 {
            return Err(format!("已有相同进程正在运行（锁文件：{}）", lock_path.display()));
        }
    }
    Ok(InstanceLock { _file: file })
}

fn print_help() {
    println!(
        "H-Cue 自动预热工具（Mac / 跨平台）\n\
         \n\
         用法：\n\
         \x20 hcue-prewarm probe [--data-dir <dir>]                   只读探测三家 CLI 与额度（不发预热请求）\n\
         \x20 hcue-prewarm test-ping [--pools <list>]                 隔离目录实测预热请求（不写防重记录）\n\
         \x20 hcue-prewarm run [--data-dir <dir>] [--pools <list>]    无界面常驻自动预热守护（pools=codex,gemini,claude）\n\
         \x20 hcue-prewarm ui [--data-dir <dir>] [--port 18731] [--readonly|--live] [--open] [--token <tok>] [--embed]\n\
         \x20                                                         启动本地可视化面板（默认只读演示模式，安全不耗 token）"
    );
}

fn parse_pools(raw: &str) -> Result<(bool, u8), String> {
    let mut codex = false;
    let mut agy_mask = 0u8;
    for part in raw.split(',').map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()) {
        match part.as_str() {
            "codex" => codex = true,
            "gemini" => agy_mask |= 1,
            "claude" => agy_mask |= 2,
            other => return Err(format!("未知额度池：{other}（可选 codex,gemini,claude）")),
        }
    }
    if !codex && agy_mask == 0 {
        return Err("至少需要指定一个额度池".into());
    }
    Ok((codex, agy_mask))
}

fn cmd_probe(data_dir: &Path) -> i32 {
    if let Err(e) = fs::create_dir_all(data_dir) {
        eprintln!("无法创建数据目录：{}", e);
        return 1;
    }
    let now = prewarm::now();
    println!("数据目录：{}", data_dir.display());
    println!(
        "Codex CLI：{}",
        prewarm::executable_path()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|e| format!("未找到（{e}）"))
    );
    println!(
        "AGY CLI：  {}",
        agy::executable_path()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|e| format!("未找到（{e}）"))
    );
    println!("开始只读查询三家额度（不会发送预热请求）...");

    let stop = Arc::new(AtomicBool::new(false));
    let dir_c = data_dir.to_path_buf();
    let stop_c = stop.clone();
    let h_codex = thread::spawn(move || prewarm::query_snapshot(&dir_c, &stop_c));

    let dir_a = data_dir.to_path_buf();
    let stop_a = stop.clone();
    let h_agy = thread::spawn(move || agy::query_snapshot(&dir_a, &stop_a));

    let mut failed = false;
    match h_codex.join().unwrap_or_else(|_| Err("查询线程异常".into())) {
        Ok(q) => {
            println!(
                "  Codex  | 5小时剩 {:>3}%（{}） | 本周剩 {:>3}%（{}）",
                q.five_pct,
                quota::format_five_countdown(q.five_pct, q.five_reset, now),
                q.week_pct,
                q.week_reset.map(format_local_weekday_reset).unwrap_or_else(|| "本周重置".into())
            );
        }
        Err(e) => {
            failed = true;
            println!("  Codex  | 查询失败：{}（{}）", quota::plain_error_reason(&e), e);
        }
    }

    match h_agy.join().unwrap_or_else(|_| Err("查询线程异常".into())) {
        Ok(pools) => {
            for (i, slot) in pools.into_iter().enumerate() {
                let name = agy::NAMES[i];
                match slot {
                    Some(q) => {
                        println!(
                            "  {:6} | 5小时剩 {:>3}%（{}） | 本周剩 {:>3}%（{}）",
                            name,
                            q.five_pct,
                            quota::format_five_countdown(q.five_pct, q.five_reset, now),
                            q.week_pct,
                            q.week_reset.map(format_local_weekday_reset).unwrap_or_else(|| "本周重置".into())
                        );
                    }
                    None => {
                        failed = true;
                        println!("  {:6} | 未返回额度数据", name);
                    }
                }
            }
        }
        Err(e) => {
            failed = true;
            println!("  Gemini | 查询失败：{}（{}）", quota::plain_error_reason(&e), e);
            println!("  Claude | 查询失败：{}（{}）", quota::plain_error_reason(&e), e);
        }
    }

    if failed { 1 } else { 0 }
}

fn cmd_test_ping(codex_on: bool, agy_mask: u8) -> i32 {
    let work_root = std::env::temp_dir().join(format!("hcue-ping-test-{}", std::process::id()));
    let _ = fs::create_dir_all(&work_root);
    let stop = Arc::new(AtomicBool::new(false));
    let mut failed = false;

    println!("开始隔离目录预热实测（临时目录：{}）...", work_root.display());

    if codex_on {
        let dir = work_root.join("codex");
        match prewarm::ping_once(&dir, &stop) {
            Ok(r) => {
                println!(
                    "  Codex  | OK | session={} in={} cached={} out={}",
                    r.id, r.input_tokens, r.cached_input_tokens, r.output_tokens
                );
            }
            Err(e) => {
                failed = true;
                println!("  Codex  | FAIL | {e}");
            }
        }
    }

    for i in 0..2 {
        if agy_mask & (1 << i) == 0 {
            continue;
        }
        let name = agy::NAMES[i];
        let dir = work_root.join(name.to_ascii_lowercase());
        match agy::ping_once(&dir, i, &stop) {
            Ok(r) => {
                println!(
                    "  {:6} | OK | session={} in={} cache={} out={} think={}",
                    name, r.id, r.input_tokens, r.cache_read_tokens, r.output_tokens, r.thinking_tokens
                );
            }
            Err(e) => {
                failed = true;
                println!("  {:6} | FAIL | {e}", name);
            }
        }
    }

    let _ = fs::remove_dir_all(&work_root);
    if failed { 1 } else { 0 }
}

fn sleep_until_or_stop(target: u64, stop: &AtomicBool) {
    loop {
        if stop.load(Ordering::Acquire) || signal_stopped() {
            stop.store(true, Ordering::Release);
            break;
        }
        let now = prewarm::now();
        if now >= target {
            break;
        }
        thread::sleep(Duration::from_millis(500));
    }
}

fn cmd_run(data_dir: &Path, codex_on: bool, agy_mask: u8) -> i32 {
    let _lock = match acquire_lock(data_dir, "hcue-prewarm.lock") {
        Ok(l) => l,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    install_signal_handlers();
    let stop = Arc::new(AtomicBool::new(false));
    let mut pools = Vec::new();
    if codex_on {
        pools.push("codex");
    }
    if agy_mask & 1 != 0 {
        pools.push("gemini");
    }
    if agy_mask & 2 != 0 {
        pools.push("claude");
    }
    println!(
        "[{}] START pid={} data_dir={} pools={}",
        format_local_hms(prewarm::now()),
        std::process::id(),
        data_dir.display(),
        pools.join(",")
    );

    let mut handles = Vec::new();
    if codex_on {
        let dir = data_dir.to_path_buf();
        let stop_c = stop.clone();
        handles.push(thread::spawn(move || {
            let mut failures = 0u8;
            while !stop_c.load(Ordering::Acquire) && !signal_stopped() {
                let res = prewarm::run(&dir, &stop_c);
                let now = prewarm::now();
                let next = match res {
                    Ok(o) => {
                        failures = 0;
                        if let Some(r) = &o.receipt {
                            println!(
                                "[{}] codex PING session={} in={} cached={} out={}",
                                format_local_hms(now),
                                r.id,
                                r.input_tokens,
                                r.cached_input_tokens,
                                r.output_tokens
                            );
                        }
                        let wait = o.due.saturating_sub(now).max(1);
                        println!(
                            "[{}] codex ok five_used={:.1}% week_used={:.1}% sent={} next_in={}s",
                            format_local_hms(now),
                            o.used,
                            o.week,
                            o.sent,
                            wait
                        );
                        now.saturating_add(wait)
                    }
                    Err(e) => {
                        failures = failures.saturating_add(1);
                        let delay = prewarm::retry_delay(failures).unwrap_or(1800);
                        eprintln!(
                            "[{}] codex err={} retry_in={}s failures={}",
                            format_local_hms(now),
                            e,
                            delay,
                            failures
                        );
                        now.saturating_add(delay)
                    }
                };
                sleep_until_or_stop(next, &stop_c);
            }
        }));
    }

    if agy_mask != 0 {
        let dir = data_dir.to_path_buf();
        let stop_a = stop.clone();
        handles.push(thread::spawn(move || {
            let mut failures = 0u8;
            while !stop_a.load(Ordering::Acquire) && !signal_stopped() {
                let results = agy::run(&dir, agy_mask, &stop_a);
                let now = prewarm::now();
                let mut earliest: Option<u64> = None;
                let mut any_err = false;
                for (i, res) in results {
                    let name = agy::NAMES[i].to_ascii_lowercase();
                    match res {
                        Ok(o) => {
                            if let Some(r) = &o.receipt {
                                println!(
                                    "[{}] {} PING session={} in={} cache={} out={} think={}",
                                    format_local_hms(now),
                                    name,
                                    r.id,
                                    r.input_tokens,
                                    r.cache_read_tokens,
                                    r.output_tokens,
                                    r.thinking_tokens
                                );
                            }
                            let wait = o.due.saturating_sub(now).max(1);
                            println!(
                                "[{}] {} ok five_left={:.1}% week_left={:.1}% sent={} next_in={}s",
                                format_local_hms(now),
                                name,
                                o.left * 100.0,
                                o.week * 100.0,
                                o.receipt.is_some(),
                                wait
                            );
                            let due = now.saturating_add(wait);
                            earliest = Some(earliest.map_or(due, |e| e.min(due)));
                        }
                        Err(e) => {
                            any_err = true;
                            eprintln!("[{}] {} err={}", format_local_hms(now), name, e);
                        }
                    }
                }
                let next = if any_err && earliest.is_none() {
                    failures = failures.saturating_add(1);
                    let delay = prewarm::retry_delay(failures).unwrap_or(1800);
                    eprintln!(
                        "[{}] agy retry_in={}s failures={}",
                        format_local_hms(now),
                        delay,
                        failures
                    );
                    now.saturating_add(delay)
                } else {
                    if !any_err {
                        failures = 0;
                    }
                    earliest.unwrap_or_else(|| now.saturating_add(1800))
                };
                sleep_until_or_stop(next, &stop_a);
            }
        }));
    }

    while !signal_stopped() {
        thread::sleep(Duration::from_millis(300));
    }
    stop.store(true, Ordering::Release);
    for h in handles {
        let _ = h.join();
    }
    println!("[{}] STOP", format_local_hms(prewarm::now()));
    0
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut idx = 0usize;
    let cmd = match args.first().map(String::as_str) {
        Some("probe") => {
            idx = 1;
            "probe"
        }
        Some("test-ping") => {
            idx = 1;
            "test-ping"
        }
        Some("run") => {
            idx = 1;
            "run"
        }
        Some("ui") => {
            idx = 1;
            "ui"
        }
        Some("-h") | Some("--help") | Some("help") => {
            print_help();
            return;
        }
        _ => "run",
    };

    let mut data_dir = default_data_dir();
    let mut pools_arg: Option<String> = None;
    let mut port: u16 = 18731;
    let mut readonly = true;
    let mut auto_open = false;
    let mut token: Option<String> = None;
    let mut embed = false;

    while idx < args.len() {
        match args[idx].as_str() {
            "--data-dir" => {
                if let Some(v) = args.get(idx + 1) {
                    data_dir = PathBuf::from(v);
                    idx += 2;
                } else {
                    eprintln!("缺少 --data-dir 参数值");
                    std::process::exit(2);
                }
            }
            "--pools" => {
                if let Some(v) = args.get(idx + 1) {
                    pools_arg = Some(v.clone());
                    idx += 2;
                } else {
                    eprintln!("缺少 --pools 参数值");
                    std::process::exit(2);
                }
            }
            "--port" => {
                if let Some(v) = args.get(idx + 1).and_then(|s| s.parse::<u16>().ok()) {
                    port = v;
                    idx += 2;
                } else {
                    eprintln!("--port 必须为 1..65535 的端口号");
                    std::process::exit(2);
                }
            }
            "--readonly" => {
                readonly = true;
                idx += 1;
            }
            "--live" => {
                readonly = false;
                idx += 1;
            }
            "--open" => {
                auto_open = true;
                idx += 1;
            }
            "--token" => {
                if let Some(v) = args.get(idx + 1) {
                    token = if v.is_empty() { None } else { Some(v.clone()) };
                    idx += 2;
                } else {
                    eprintln!("缺少 --token 参数值");
                    std::process::exit(2);
                }
            }
            "--embed" => {
                embed = true;
                idx += 1;
            }
            "-h" | "--help" => {
                print_help();
                return;
            }
            other => {
                eprintln!("无法识别的参数：{other}");
                print_help();
                std::process::exit(2);
            }
        }
    }

    let code = match cmd {
        "probe" => cmd_probe(&data_dir),
        "test-ping" => match parse_pools(pools_arg.as_deref().unwrap_or("codex,gemini")) {
            Ok((codex, agy_mask)) => cmd_test_ping(codex, agy_mask),
            Err(e) => {
                eprintln!("{e}");
                2
            }
        },
        "ui" => ui::serve(&data_dir, port, readonly, auto_open, token, embed),
        _ => match parse_pools(pools_arg.as_deref().unwrap_or("codex,gemini,claude")) {
            Ok((codex, agy_mask)) => cmd_run(&data_dir, codex, agy_mask),
            Err(e) => {
                eprintln!("{e}");
                2
            }
        },
    };
    std::process::exit(code);
}
