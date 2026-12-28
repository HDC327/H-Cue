//! One writer (the window thread), one cancellable worker per quota pool.
mod runner;
use crate::{
    agy, atomic, prewarm,
    quota::{ProviderId, ProviderQuota},
    unique_id, R,
};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU8, Ordering},
        Arc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

static RESERVED: AtomicU8 = AtomicU8::new(0);
pub(crate) fn reserved(pool: usize) -> bool {
    RESERVED.load(Ordering::Acquire) & (1 << pool) != 0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Armed,
    Running,
    Paused,
    Done,
    Failed,
}
use Status::*;

#[derive(Clone, Debug)]
pub struct Task {
    pub id: String,
    pub spec_path: Option<PathBuf>,
    pub repo_root: PathBuf,
    pub worktree_path: Option<PathBuf>,
    pub branch: String,
    pub status: Status,
    pub resume_opt_in: bool,
    pub fire_at: u64,
    pub attempt_at: u64,
    pub summary: String,
    base: String,
    unread: bool,
    pub chain: bool,
    retries: u8,
    retry_at: u64,
}

impl Task {
    pub fn name(&self) -> String {
        self.spec_path
            .as_ref()
            .unwrap_or(&self.repo_root)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into()
    }
    pub fn pending(&self) -> bool {
        !matches!(self.status, Done | Failed)
    }
    fn active(&self) -> bool {
        self.pending() && (self.status != Paused || self.resume_opt_in)
    }
    fn fail(&mut self, why: &str) {
        self.status = Failed;
        self.summary = why.into();
        self.resume_opt_in = false;
    }
    fn json(&self) -> Value {
        json!({"id":self.id, "kind": if self.spec_path.is_some() {"new_spec"} else {"resume"},
            "spec_path": self.spec_path,"repo_root":self.repo_root,"worktree_path":self.worktree_path,
            "branch":self.branch,"fire_at":self.fire_at,"attempt_at":self.attempt_at,
            "status":format!("{:?}",self.status),"resume_opt_in":self.resume_opt_in,
            "base":self.base,"summary":self.summary,"unread":self.unread,"chain":self.chain,
            "retries":self.retries,"retry_at":self.retry_at})
    }
    fn parse(v: &Value) -> Option<Self> {
        let id = v["id"].as_str()?;
        if id.is_empty() || !id.bytes().all(|c| c.is_ascii_digit() || c == b'-') {
            return None;
        }
        let repo_root = PathBuf::from(v["repo_root"].as_str()?);
        let spec_path = match v["kind"].as_str()? {
            "resume" => None,
            "new_spec" => Some(PathBuf::from(v["spec_path"].as_str()?)),
            _ => return None,
        };
        let worktree_path = v["worktree_path"].as_str().map(PathBuf::from);
        if !repo_root.is_absolute()
            || worktree_path
                .as_ref()
                .is_some_and(|p| *p != runner::worktree(id))
        {
            return None;
        }
        let status = match v["status"].as_str()? {
            "Armed" => Armed,
            "Running" => Running,
            "Done" => Done,
            "Paused" => Paused,
            "Failed" => Failed,
            _ => return None,
        };
        Some(Self {
            id: id.into(),
            repo_root,
            spec_path,
            worktree_path,
            base: v["base"].as_str().unwrap_or_default().to_string(),
            branch: v["branch"].as_str()?.into(),
            status,
            resume_opt_in: v["resume_opt_in"].as_bool()?,
            fire_at: v["fire_at"].as_u64()?,
            attempt_at: v["attempt_at"].as_u64()?,
            summary: v["summary"].as_str()?.into(),
            unread: v["unread"].as_bool().unwrap_or(false),
            chain: v["chain"].as_bool().unwrap_or(false),
            retries: v["retries"].as_u64().unwrap_or(0).min(3) as u8,
            retry_at: v["retry_at"].as_u64().unwrap_or(0),
        })
    }
}

pub type Pools = [Vec<Task>; 3];
enum Event {
    Quota(R<ProviderQuota>),
    Exit(R<runner::Exit>),
}
struct Worker {
    id: String,
    cancel: Arc<AtomicBool>,
    handle: JoinHandle<Event>,
}
impl Worker {
    fn stop(&self) {
        self.cancel.store(true, Ordering::Release)
    }
}
#[derive(Default)]
pub struct Scheduler {
    pub pools: Pools,
    workers: [Option<Worker>; 3],
    pub error: Option<String>,
    root: PathBuf,
}

pub fn trigger(q: Option<ProviderQuota>, now: u64) -> R<u64> {
    let Some(q) = q else {
        return Err("请先刷新额度".into());
    };
    match q.five_reset.filter(|&t| t > now) {
        Some(t) => Ok(t.saturating_add(120)),
        None if q.five_pct == 100 => Err("当前额度已满，等待下次消耗后可预约".into()),
        _ => Err("重置时间未知，请刷新额度".into()),
    }
}

fn query(root: &Path, pool: usize, stop: &AtomicBool) -> R<ProviderQuota> {
    if pool == 0 {
        prewarm::query_snapshot(root, stop)
    } else {
        agy::query_snapshot(root, stop)?[pool - 1].ok_or("未返回此额度池".into())
    }
}

fn eligible(q: ProviderQuota, chain: bool) -> bool {
    q.week_pct > 0 && q.five_pct >= if chain { 6 } else { 80 }
}

impl Scheduler {
    pub fn load(root: &Path) -> Self {
        let mut s = Self {
            root: root.into(),
            ..Self::default()
        };
        let raw = match fs::read_to_string(root.join("tasks-state.json")) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return s,
            r => r.ok(),
        };
        let parse = || -> Option<Pools> {
            let v: Value = serde_json::from_str(raw.as_deref()?).ok()?;
            let mut pools = Pools::default();
            let mut ids = std::collections::HashSet::new();
            for p in ProviderId::ALL {
                for item in v[p.key()].as_array()? {
                    let t = Task::parse(item)?;
                    if !ids.insert(t.id.clone()) {
                        return None;
                    }
                    pools[p.index()].push(t);
                }
            }
            Some(pools)
        };
        if let Some(pools) = parse() {
            s.pools = pools;
            let mut recovered = false;
            for t in s.pools.iter_mut().flatten().filter(|t| t.status == Running) {
                t.fail("上次中断，请检查现场");
                recovered = true;
            }
            if recovered {
                let _ = s.save();
            }
        } else {
            s.error = Some("预约记录损坏，请检查文件".into())
        }
        s.update_reservations();
        s
    }
    fn update_reservations(&self) {
        let mut mask = 0;
        for (i, p) in self.pools.iter().enumerate() {
            if p.iter().find(|t| t.pending()).is_some_and(Task::active) {
                mask |= 1 << i
            }
        }
        RESERVED.store(mask, Ordering::Release);
    }
    fn save(&mut self) -> R<()> {
        self.update_reservations();
        let mut v = json!({});
        for p in ProviderId::ALL {
            v[p.key()] = Value::Array(self.pools[p.index()].iter().map(Task::json).collect());
        }
        atomic(&self.root.join("tasks-state.json"), &v.to_string()).map_err(|_| {
            let msg = "预约保存失败，请检查写入权限".to_string();
            self.error = Some(msg.clone());
            msg
        })
    }
    pub fn active(&self) -> bool {
        self.pools.iter().flatten().any(Task::active)
    }
    pub fn running(&self) -> bool {
        self.pools.iter().flatten().any(|t| t.status == Running)
    }
    pub fn failed(&self) -> bool {
        self.error.is_some() || self.pools.iter().flatten().any(|t| t.status == Failed)
    }
    pub fn unread(&self) -> bool {
        self.pools.iter().flatten().any(|t| t.unread)
    }
    pub fn acknowledge(&mut self) {
        if self.unread() {
            for t in self.pools.iter_mut().flatten() {
                t.unread = false
            }
            let _ = self.save();
        }
    }
    pub fn add(&mut self, pool: usize, path: &Path, new_spec: bool, fire_at: u64) -> R<()> {
        if let Some(e) = &self.error {
            return Err(e.clone());
        }
        let (repo_root, spec_path) = runner::validate(path, new_spec)?;
        if self.pools[pool].iter().any(|t| {
            t.pending()
                && match (&t.spec_path, &spec_path) {
                    (Some(a), Some(b)) => a == b,
                    (None, None) => t.repo_root == repo_root,
                    _ => false,
                }
        }) {
            return Err("这个任务已经在队列里了".into());
        }
        self.pools[pool].push(Task {
            id: unique_id(),
            repo_root,
            spec_path,
            worktree_path: None,
            base: String::new(),
            branch: String::new(),
            status: Armed,
            resume_opt_in: false,
            fire_at,
            attempt_at: 0,
            summary: String::new(),
            unread: false,
            chain: false,
            retries: 0,
            retry_at: 0,
        });
        if let Err(e) = self.save() {
            self.pools[pool].pop();
            self.update_reservations();
            return Err(e);
        }
        Ok(())
    }
    pub fn action(
        &mut self,
        pool: usize,
        row: usize,
        toggle: bool,
        q: Option<ProviderQuota>,
    ) -> R<()> {
        let t = &mut self.pools[pool][row];
        if let Some(w) = &self.workers[pool] {
            if t.id == w.id {
                w.stop()
            }
        }
        if t.status == Running {
            return Ok(());
        }
        if let Some(e) = &self.error {
            return Err(e.clone());
        }
        if t.status == Paused && toggle {
            t.resume_opt_in = !t.resume_opt_in;
            if t.resume_opt_in {
                t.fire_at = trigger(q, prewarm::now()).unwrap_or(0);
                t.summary = "已限流暂停".into();
                t.retries = 0;
                t.retry_at = 0;
            }
        } else {
            if t.status == Paused && t.worktree_path.is_some() {
                runner::discard(t)?;
            }
            self.pools[pool].remove(row);
        }
        self.save()
    }
    fn spawn(
        &mut self,
        pool: usize,
        id: String,
        f: impl FnOnce(PathBuf, Arc<AtomicBool>) -> Event + Send + 'static,
    ) {
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let root = self.root.clone();
        self.workers[pool] = Some(Worker {
            id,
            cancel,
            handle: thread::spawn(move || f(root, stop)),
        });
    }
    // Only a fresh query for this exact head can authorize a launch.
    fn checked(&mut self, pool: usize, i: usize, q: R<ProviderQuota>, now: u64) {
        let t = &mut self.pools[pool][i];
        if t.fire_at == 0 {
            if let Ok(at) = trigger(q.as_ref().ok().copied(), now) {
                t.fire_at = at;
                t.retry_at = 0;
                t.retries = 0;
                return;
            }
        } else if q.as_ref().is_ok_and(|&v| eligible(v, t.chain)) {
            let resume = t.status == Paused || t.spec_path.is_none();
            if !resume {
                t.worktree_path = Some(runner::worktree(&t.id));
                t.branch = runner::branch(t);
            }
            t.status = Running;
            t.attempt_at = now;
            t.resume_opt_in = false;
            t.summary.clear();
            let task = t.clone();
            if self.save().is_err() {
                self.pools[pool][i].fail("未保存，未执行");
                return;
            }
            self.spawn(pool, task.id.clone(), move |root, stop| {
                Event::Exit(runner::run(&root, pool, &task, resume, &stop))
            });
            return;
        } else if t.chain {
            if let Ok(at) = trigger(q.as_ref().ok().copied(), now) {
                t.chain = false;
                t.fire_at = at;
                t.retry_at = 0;
                t.retries = 0;
                return;
            }
        }
        if t.retries < 3 {
            t.retries += 1;
            t.retry_at = now + 60;
        } else if t.status == Paused {
            t.resume_opt_in = false;
            t.summary = "未确认回满".into();
        } else {
            // One retry budget per reset, even with multiple slots waiting.
            let reason = if q.is_ok() {
                "额度未回满"
            } else {
                "额度查询失败"
            };
            for due in self.pools[pool]
                .iter_mut()
                .filter(|n| n.status == Armed && n.fire_at <= now)
            {
                due.fail(reason);
            }
        }
    }
    fn finished(&mut self, pool: usize, i: usize, result: R<runner::Exit>, now: u64) {
        let list = &mut self.pools[pool];
        let t = &mut list[i];
        t.chain = false;
        match result {
            Ok(runner::Exit::Limited(base)) => {
                t.base = base;
                t.status = Paused;
                t.resume_opt_in = false;
                t.fire_at = 0;
                t.summary = "已限流暂停".into();
            }
            Ok(runner::Exit::Complete) => {
                t.status = Done;
                t.unread = true;
                t.worktree_path = None;
                if let Some(next) = list
                    .iter_mut()
                    .find(|n| n.pending())
                    .filter(|n| n.fire_at <= now)
                {
                    next.chain = true;
                    next.retry_at = 0;
                    next.retries = 0;
                }
            }
            Err(e) => t.fail(&e),
        }
    }
    pub fn tick(&mut self, now: u64) -> bool {
        let mut changed = false;
        for pool in 0..3 {
            if self.workers[pool]
                .as_ref()
                .is_some_and(|w| w.handle.is_finished())
            {
                let w = self.workers[pool].take().unwrap();
                let event = w
                    .handle
                    .join()
                    .unwrap_or_else(|_| Event::Exit(Err("任务线程异常".into())));
                if let Some(i) = self.pools[pool].iter().position(|t| t.id == w.id) {
                    match event {
                        Event::Quota(q)
                            if !w.cancel.load(Ordering::Acquire) && self.error.is_none() =>
                        {
                            self.checked(pool, i, q, now)
                        }
                        Event::Quota(_) => continue,
                        Event::Exit(r) => self.finished(pool, i, r, now),
                    }
                    if self.pools[pool][i].status != Running {
                        let _ = self.save();
                    }
                    changed = true;
                }
            }
            if self.error.is_some() || self.workers[pool].is_some() {
                continue;
            }
            let Some(t) = self.pools[pool].iter().find(|t| t.pending()) else {
                continue;
            };
            if !t.active() || t.status == Running || now < t.fire_at.max(t.retry_at) {
                continue;
            }
            let chain = t.chain;
            self.spawn(pool, t.id.clone(), move |root, stop| {
                let q = query(&root, pool, &stop);
                if chain && q.as_ref().is_ok_and(|&v| eligible(v, true)) {
                    for _ in 0..50 {
                        if stop.load(Ordering::Acquire) {
                            break;
                        }
                        thread::sleep(Duration::from_millis(100));
                    }
                }
                Event::Quota(q)
            });
        }
        changed
    }
    pub fn shutdown(&mut self) {
        for w in self.workers.iter().flatten() {
            w.stop()
        }
        for pool in 0..3 {
            if let Some(w) = self.workers[pool].take() {
                let result = w.handle.join();
                if let Some(i) = self.pools[pool]
                    .iter()
                    .position(|t| t.id == w.id && t.status == Running)
                {
                    let r = match result {
                        Ok(Event::Exit(r)) => r,
                        _ => Err("退出时中止".into()),
                    };
                    self.finished(pool, i, r, prewarm::now());
                    let _ = self.save();
                }
            }
        }
    }
}
#[cfg(test)]
mod tests;
