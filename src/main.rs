#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#[cfg(windows)]
mod render;
#[cfg(windows)]
mod native;
#[cfg(windows)]
use win_app::sheet;

#[cfg(not(windows))]
fn main() {
    eprintln!("H-Cue GUI 仅支持 Windows，请改用 `hcue-prewarm`（如 `hcue-prewarm ui` 或 `hcue-prewarm probe`）。");
    std::process::exit(1);
}

#[cfg(windows)]
fn main() {
    win_app::main();
}

#[cfg(windows)]
mod win_app {
use super::{native, render};
#[path = "../sheet.rs"]
pub(super) mod sheet;

use std::{
    cell::RefCell,
    fs,
    ptr::{null, null_mut},
    sync::{
        atomic::{AtomicBool, AtomicIsize, Ordering},
        mpsc::{self, Receiver, Sender},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::{LibraryLoader::*, Threading::*},
    UI::{
        Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK},
        Input::KeyboardAndMouse::*,
        WindowsAndMessaging::*,
    },
};
use promptbox_rust::{
    self as bank, agy, task,
    prewarm::{self, Outcome},
    quota::{self, CapsuleState, ProviderQuota, QuotaSnapshot},
    Benefit, BUILTIN_BENEFITS, CoverMode, Prompt, R, TAB_QUOTA,
};
#[cfg(feature = "diagnostics")]
use promptbox_rust::TAB_BENEFITS;
use render::{Hit, PanelData, wide, CAP_H, CAP_W, MAX_ROWS, W};

const CAPS: &str = "HDC.RustPromptCapsule.V3";
const PANEL: &str = "HDC.RustPromptFlyout.V3";

const TICK: usize = 1;
const HIDE: usize = 2;
const STATUS: usize = 3;
const RECOVER: usize = 4;
const WARM_TIMER: usize = 5;
const AGY_TIMER: usize = 6;
const REFRESH_TIMER: usize = 7;
const TASK_TIMER: usize = 8;
const PULSE: usize = 9;
const SCROLL_TIMER: usize = 10;
const PICK: u32 = WM_APP + 10;

const MSG_SYNC: u32 = WM_APP + 3;
const SHOW: u32 = WM_APP + 4;
const MSG_FOREGROUND: u32 = WM_APP + 5;
const MSG_WARM: u32 = WM_APP + 6;
const MSG_AGY: u32 = WM_APP + 7;
const MSG_QUOTA_CODEX: u32 = WM_APP + 8;
const MSG_QUOTA_AGY: u32 = WM_APP + 9;
const WM_MOUSELEAVE: u32 = 0x02A3;

const STATUS_MS: u32 = 2400;

static CAP_FOR_EVENT: AtomicIsize = AtomicIsize::new(0);

unsafe extern "system" fn foreground_event(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
    let cap = CAP_FOR_EVENT.load(Ordering::Relaxed);
    if cap != 0 {
        PostMessageW(cap as HWND, MSG_FOREGROUND, 0, 0);
    }
}

struct App {
    cap: HWND,
    panel: HWND,
    items: Vec<Prompt>,
    benefits: Vec<Benefit>,
    tab: usize,
    scroll: usize,
    panel_open: bool,
    cap_hover: bool,
    hover: Hit,
    modal: bool,
    busy: bool,
    status: String,
    status_accent: bool,
    status_start: Option<Instant>,
    drag: Option<(i32, i32)>,
    dragged: bool,
    hide_start: Option<Instant>,
    bar: RECT,
    x: i32,
    remember_x: i32,
    y: i32,
    rx: Receiver<R<String>>,
    tx: Sender<R<String>>,
    last_hit: Option<bool>,
    cover_mode: CoverMode,
    recovery_until: Option<Instant>,
    root: std::path::PathBuf,

    // 额度快照与只读刷新（与预热开关完全解耦）
    scheduler: task::Scheduler,
    wake: bool,
    pulse: Option<Instant>,
    menu: Option<usize>,
    sheet: Option<sheet::Sheet>,
    scroll_target: usize,
    quota: QuotaSnapshot,
    refilled_ack: bool,
    codex_refreshing: bool,
    agy_refreshing: bool,
    quota_codex_tx: Sender<R<ProviderQuota>>,
    quota_codex_rx: Receiver<R<ProviderQuota>>,
    quota_agy_tx: Sender<R<[Option<ProviderQuota>; 2]>>,
    quota_agy_rx: Receiver<R<[Option<ProviderQuota>; 2]>>,

    // 自动预热开关与安全发送线程
    warm_enabled: bool,
    warm_failures: u8,
    warm_cancel: Option<Arc<AtomicBool>>,
    warm_worker: Option<thread::JoinHandle<()>>,
    warm_tx: Sender<R<Outcome>>,
    warm_rx: Receiver<R<Outcome>>,
    agy_mask: u8,
    agy_cancel: Option<Arc<AtomicBool>>,
    agy_worker: Option<thread::JoinHandle<()>>,
    agy_tx: Sender<agy::Results>,
    agy_rx: Receiver<agy::Results>,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

impl App {
    fn warm_flags(&self) -> [bool; 3] {
        [
            self.warm_enabled,
            self.agy_mask & 1 != 0,
            self.agy_mask & 2 != 0,
        ]
    }

    fn capsule_state(&self) -> CapsuleState {
        let base=quota::compute_capsule_state(
            &self.quota.providers,
            self.warm_flags(),
            self.refilled_ack,
        );
        quota::task_state(base,self.scheduler.failed() || self.wake!=self.scheduler.active(),
                          self.scheduler.active(),self.scheduler.unread())
    }

    unsafe fn sync_tasks(&mut self) {
        let active=self.scheduler.active();
        if self.wake!=active {
            let ok=if active {native::acquire_wake_lock()} else {native::release_wake_lock()};
            if ok { self.wake=active; }
            native::log("wake", &format!("system_required={active} success={ok}"));
        }
        if self.scheduler.running() && self.pulse.is_none(){
            self.pulse=Some(Instant::now());
            SetTimer(self.cap,PULSE,40,None);
        } else if !self.scheduler.running() && self.pulse.take().is_some(){
            KillTimer(self.cap,PULSE);
        }
        if self.tab==TAB_QUOTA {
            self.scroll=self.scroll.min(render::max_scroll(&self.scheduler.pools));
            self.scroll_target=self.scroll_target.min(render::max_scroll(&self.scheduler.pools));
        }
        self.render_cap();
        self.redraw();
    }

    unsafe fn picked(&mut self, pool:usize, new_spec:bool, selection:R<Option<std::path::PathBuf>>) {
        self.modal=false;
        let result=selection.and_then(|path|{
            let Some(path)=path else{return Ok(false)};
            if !new_spec{
                self.scan_sheet(pool,self.sheet.as_ref().and_then(|s|s.binding()),Some(path));
                return Ok(true)
            }
            let (repo, spec) = task::Scheduler::validate_spec_path(&path)?;
            self.model_sheet(pool, sheet::DraftTarget::NewSpec { repo, spec });
            Ok(true)
        });
        match result {
            Ok(true) => {
                native::log("pick", &format!("pool={pool}; new_spec={new_spec}; opened_sheet=true"));
                self.cancel_hide();
                if !self.panel_open {
                    self.panel_open = true;
                }
                self.sync_tasks();
                native::show_top(self.panel);
            }
            Ok(false) => {
                native::log("pick", &format!("pool={pool}; new_spec={new_spec}; cancelled"));
                self.sync_tasks();
                if self.sheet.is_none() {
                    self.schedule_hide();
                }
            }
            Err(e) => {
                native::log("pick-error", &format!("pool={pool}; new_spec={new_spec}; err={e}"));
                if new_spec {
                    self.pick_error_sheet(pool, &e);
                    self.cancel_hide();
                    if !self.panel_open {
                        self.panel_open = true;
                    }
                    self.sync_tasks();
                    native::show_top(self.panel);
                } else {
                    self.set_status(&e,false,true);
                    self.sync_tasks();
                }
            }
        }
    }

    fn header_status(&self) -> (String, bool) {
        if !self.status.is_empty() {
            return (self.status.clone(), self.status_accent);
        }
        if self.tab == TAB_QUOTA {
            if let Some(e)=self.scheduler.error.as_ref().or(self.scheduler.discovery_error.as_ref()){return (e.clone(),false)}
            if self.wake != self.scheduler.active() {return ("系统防休眠设置失败".into(),false)}
            if let Hit::CopyBranch(pool, row) = self.hover {
                if let Some(t) = self.scheduler.pools[pool].get(row) {
                    return (t.branch.clone(), true);
                }
            }
            if self.codex_refreshing || self.agy_refreshing {
                return ("刷新中…".into(), false);
            }
            return (self.quota.freshness_label(prewarm::now()), false);
        }
        (String::new(), false)
    }

    unsafe fn set_status(&mut self, text: &str, accent: bool, auto_clear: bool) {
        KillTimer(self.cap, STATUS);
        self.status = text.into();
        self.status_accent = accent;
        if auto_clear {
            self.status_start = Some(Instant::now());
            SetTimer(self.cap, STATUS, STATUS_MS, None);
        } else {
            self.status_start = None;
        }
    }

    unsafe fn render_cap(&mut self) {
        let state = self.capsule_state();
        if let Ok(s) = render::capsule_frame(self.cap_hover, state,self.pulse.map(|t|t.elapsed().as_millis())) {
            let _ = s.update(self.cap, self.x, self.y);
        }
    }

    unsafe fn panel_position(&self, h: i32) -> (i32, i32) {
        let (_, work) = native::screen_at(POINT { x: self.x, y: self.y });
        bank::flyout_position(
            (self.x, self.y, self.x + CAP_W, self.y + CAP_H),
            (work.left, work.top, work.right, work.bottom),
            W,
            h,
        )
    }

    unsafe fn redraw(&mut self) {
        if !self.panel_open { return; }
        let (status, status_accent) = self.header_status();
        let is_refresh_busy = self.tab == TAB_QUOTA && (self.codex_refreshing || self.agy_refreshing);
        let data = PanelData {
            items: &self.items,
            benefits: &self.benefits,
            tab: self.tab,
            scroll: self.scroll,
            hover: self.hover,
            busy: if self.tab == TAB_QUOTA { is_refresh_busy } else { self.busy },
            status: &status,
            status_accent,
            pools: &self.scheduler.pools,
            menu: self.menu,auto:self.scheduler.since!=0,sheet:self.sheet.as_ref(),
            quota: &self.quota,
            warm_enabled: self.warm_flags(),
            refilled_ack: self.refilled_ack,
            now: prewarm::now(),
        };
        if let Ok(s) = render::panel(&data, native::local_weekday_reset) {
            let (x, y) = self.panel_position(s.h);
            let _ = s.update(self.panel, x, y);
        }
    }

    unsafe fn place(&mut self) {
        self.bar = native::taskbar();
        if self.bar.right - self.bar.left < CAP_W || self.bar.bottom - self.bar.top < 12 { return; }
        self.x = self.remember_x.clamp(self.bar.left + 5, (self.bar.right - CAP_W - 5).max(self.bar.left + 5));
        self.y = self.bar.top + (self.bar.bottom - self.bar.top - CAP_H).max(0) / 2;
        self.render_cap();
        self.ensure_cap();
    }

    unsafe fn stop_recovery(&mut self) {
        KillTimer(self.cap, RECOVER);
        self.recovery_until = None;
    }

    unsafe fn ensure_cap(&mut self) {
        let (screen, _) = native::screen_at(POINT { x: self.x, y: self.y });
        let mode = native::foreground_mode(screen, self.cap, self.panel);
        if mode != self.cover_mode {
            self.cover_mode = mode;
            native::log("cover", &format!("{mode:?}"));
        }
        let bar_hidden = self.bar.bottom.min(screen.bottom) - self.bar.top.max(screen.top) < 15;
        if self.modal {
            return;
        }
        if bar_hidden || mode == CoverMode::Fullscreen {
            self.hide();
            ShowWindow(self.cap, SW_HIDE);
            self.last_hit = None;
            self.stop_recovery();
            return;
        }
        if mode == CoverMode::TopmostOverlay {
            self.hide();
            self.last_hit = None;
            self.stop_recovery();
            return;
        }
        if IsWindowVisible(self.cap) == 0 || !native::hit_own(self.cap) {
            native::show_top(self.cap);
        }
        let hit = native::hit_own(self.cap);
        if hit {
            self.stop_recovery();
        } else if self.recovery_until.is_none() {
            self.recovery_until = Some(Instant::now() + Duration::from_millis(500));
            SetTimer(self.cap, RECOVER, 45, None);
        }
        if self.last_hit != Some(hit) {
            self.last_hit = Some(hit);
            native::log("capsule", &format!("hit={hit}; visible={}", IsWindowVisible(self.cap) != 0));
        }
    }

    unsafe fn on_enter_quota_tab(&mut self) {
        self.scheduler.acknowledge();
        self.render_cap();
        if !self.refilled_ack && self.quota.providers.iter().any(|p| p.refilled) {
            self.refilled_ack = true;
            if self.quota.clear_refilled() {
                let _ = self.quota.save(&self.root);
            }
            self.render_cap();
        }
        if self.quota.is_stale(prewarm::now()) {
            self.refresh_all_quotas(false);
        }
    }

    unsafe fn open(&mut self) {
        if self.modal || self.panel_open || self.dragged || IsWindowVisible(self.cap) == 0 { return; }
        self.scroll = 0;
        self.scroll_target=0;
        self.panel_open = true;
        self.hover = Hit::None;
        self.hide_start = None;
        KillTimer(self.cap, HIDE);

        if self.tab == TAB_QUOTA {
            self.on_enter_quota_tab();
        }

        self.render_cap();
        self.redraw();
        native::show_top(self.panel);
        self.ensure_cap();
    }

    unsafe fn hide(&mut self) {
        if self.panel_open {
            ShowWindow(self.panel, SW_HIDE);
            self.panel_open = false;
            self.sheet=None;
            self.menu=None;
            KillTimer(self.cap,SCROLL_TIMER);
            self.hover = Hit::None;
            KillTimer(self.cap, HIDE);
            self.hide_start = None;
        }
    }

    unsafe fn schedule_hide(&mut self) {
        if self.panel_open && !self.modal && self.sheet.is_none() {
            self.hide_start = Some(Instant::now());
            SetTimer(self.cap, HIDE, 350, None);
        }
    }

    unsafe fn cancel_hide(&mut self) {
        KillTimer(self.cap, HIDE);
        self.hide_start = None;
    }

    unsafe fn hover_cap(&mut self) {
        native::track(self.cap);
        self.cancel_hide();
        if !self.cap_hover {
            self.cap_hover = true;
            self.render_cap();
        }
        if !self.modal {
            self.open();
        }
    }

    fn panel_hit(&self, x: i32, y: i32) -> Hit {
        if let Some(s)=&self.sheet{return s.hit(x,y)}
        let disp = if self.tab < 3 { render::displayed(&self.items, self.tab, self.scroll) } else { Vec::new() };
        render::panel_hit(x, y, self.tab, &disp, self.benefits.len(),&self.scheduler.pools,self.scroll,self.menu)
    }

    unsafe fn move_panel(&mut self, x: i32, y: i32) {
        native::track(self.panel);
        self.cancel_hide();
        let h = self.panel_hit(x, y);
        if let Hit::Tab(next) = h {
            if self.tab != next {
                self.tab = next;
                KillTimer(self.cap,SCROLL_TIMER);
                self.scroll_target=0;
                self.scroll = 0;
                self.hover = h;
                if next == TAB_QUOTA {
                    self.on_enter_quota_tab();
                }
                self.redraw();
                return;
            }
        }
        if h != self.hover {
            self.hover = h;
            self.redraw();
        }
    }

    unsafe fn click_panel(&mut self, x: i32, y: i32) {
        let hit=self.panel_hit(x,y);
        if self.menu.take().is_some(){self.redraw();}
        match hit {
            Hit::Arm(pool)=>{
                KillTimer(self.cap,SCROLL_TIMER);
                self.scroll_target=self.scroll;
                self.menu=Some(pool);
                self.redraw();
            }
            Hit::Detail(p,i)=>{let id=self.scheduler.pools[p][i].id.clone();self.detail_sheet(p,&id);self.redraw();}
            Hit::Sheet(n)=>{if let Err(e)=self.sheet_click(n){self.set_status(&e,false,true)} self.sync_tasks();}
            Hit::Auto(p)=>{self.auto_sheet(p);self.redraw();}
            Hit::Pick(pool,false)=>{self.scan_sheet(pool,None,None);self.redraw();}
            Hit::Pick(pool,new_spec)=>{
                if let Err(e)=task::trigger(self.quota.providers[pool].quota,prewarm::now()){
                    self.set_status(&e,false,true);
                    self.redraw();
                    return
                }
                self.cancel_hide();
                self.modal=true;
                PostMessageW(self.cap,PICK,pool,new_spec as isize);
            }
            Hit::TaskAction(pool,row,toggle)=>{
                if let Err(e)=self.scheduler.action(pool,row,toggle,self.quota.providers[pool].quota){
                    self.set_status(&e,false,true);
                }
                self.hover=Hit::None;
                self.sync_tasks();
            }
            Hit::CopyBranch(pool,row)=>{
                let ok=native::clipboard(self.panel,&self.scheduler.pools[pool][row].branch).is_ok();
                self.set_status(if ok {"已复制分支名"}else{"复制失败"},ok,true);
                self.redraw();
            }
            Hit::Tab(next) => {
                if self.tab != next {
                    self.tab = next;
                    KillTimer(self.cap,SCROLL_TIMER);
                    self.scroll_target=0;
                    self.scroll = 0;
                    if next == TAB_QUOTA { self.on_enter_quota_tab(); }
                    self.redraw();
                }
            }
            Hit::Card(i) => {
                let shift = native::shift_down();
                let existing = if shift { native::read_clipboard_text(self.panel) } else { None };
                let (content, composed) = bank::compose_clipboard(existing.as_deref(), &self.items[i].body, shift);
                if native::clipboard(self.panel, &content).is_ok() {
                    if let Err(e) = bank::usage::record(&self.root, &self.items[i].id, composed, prewarm::now()) {
                        native::log("usage-error", &format!("{}: {e}", self.items[i].id));
                    }
                    self.set_status(if composed { "已拼装并复制" } else { "已复制" }, true, true);
                    self.hide();
                } else {
                    self.set_status("复制失败，请重试", false, true);
                    self.redraw();
                }
            }
            Hit::Benefit(i) => {
                if let Some(b) = self.benefits.get(i).cloned() {
                    match native::open_benefit_target(&b.url) {
                        Ok(local_app) => {
                            let msg = if local_app { "已启动 Gemini App".to_owned() } else { format!("已打开 {}", b.title) };
                            self.set_status(&msg, true, true);
                            native::log("benefit", &format!("opened {}; local_app={local_app}", b.id));
                            self.hide();
                        }
                        Err(e) => {
                            self.set_status("打开失败，请重试", false, true);
                            native::log("benefit-error", &format!("{}: {e}", b.id));
                            self.redraw();
                        }
                    }
                }
            }
            Hit::WarmToggle(i) => {
                if i == 0 {
                    self.toggle_codex();
                } else {
                    self.toggle_agy(i - 1);
                }
            }
            Hit::Action => {
                if self.tab == TAB_QUOTA {
                    self.refresh_all_quotas(true);
                } else {
                    self.run_sync();
                }
            }
            Hit::None => {}
        }
    }

    unsafe fn schedule_refresh_timer(&self) {
        KillTimer(self.cap, REFRESH_TIMER);
        let at = prewarm::now();
        let next_due = self.quota.next_reset_after(at).unwrap_or(at + 1800).min(at + 1800);
        let secs = next_due.saturating_sub(at).clamp(15, 1800);
        SetTimer(self.cap, REFRESH_TIMER, (secs * 1000) as u32, None);
    }

    unsafe fn refresh_all_quotas(&mut self, manual: bool) {
        self.refresh_quotas_selective(manual, true, true);
    }

    unsafe fn refresh_quotas_selective(&mut self, manual: bool, want_codex: bool, want_agy: bool) {
        if manual {
            self.scheduler.recheck();
            self.set_status("刷新中…", false, false);
        }
        // 只读拉取与预热开关完全解耦；若预热工作线程正在跑则跳过重复拉起
        if want_codex && !self.codex_refreshing && self.warm_cancel.is_none() {
            self.codex_refreshing = true;
            let root = self.root.clone();
            let tx = self.quota_codex_tx.clone();
            let cap = self.cap as usize;
            thread::spawn(move || {
                let stop = AtomicBool::new(false);
                let _ = tx.send(prewarm::query_snapshot(&root, &stop));
                PostMessageW(cap as HWND, MSG_QUOTA_CODEX, 0, 0);
            });
        }
        if want_agy && !self.agy_refreshing && self.agy_cancel.is_none() {
            self.agy_refreshing = true;
            let root = self.root.clone();
            let tx = self.quota_agy_tx.clone();
            let cap = self.cap as usize;
            thread::spawn(move || {
                let stop = AtomicBool::new(false);
                let _ = tx.send(agy::query_snapshot(&root, &stop));
                PostMessageW(cap as HWND, MSG_QUOTA_AGY, 0, 0);
            });
        }
        self.redraw();
    }

    unsafe fn codex_quota_finished(&mut self) {
        let Ok(res) = self.quota_codex_rx.try_recv() else { return };
        self.codex_refreshing = false;
        let at = prewarm::now();
        match res {
            Ok(q) => {
                self.quota.providers[0].apply_quota(q, at);
                if self.quota.providers[0].refilled && !(self.panel_open && self.tab == TAB_QUOTA) {
                    self.refilled_ack = false;
                }
                native::log("quota-codex", &format!("five_pct={}; week_pct={}; five_reset={:?}; week_reset={:?}", q.five_pct, q.week_pct, q.five_reset, q.week_reset));
            }
            Err(e) => {
                self.quota.providers[0].apply_error(&e, at);
                native::log("quota-codex-err", &e);
            }
        }
        self.quota.updated_at = at;
        let _ = self.quota.save(&self.root);
        if !self.codex_refreshing && !self.agy_refreshing && self.status == "刷新中…" {
            self.set_status("刚刚更新", true, true);
        }
        self.schedule_refresh_timer();
        self.render_cap();
        self.redraw();
    }

    unsafe fn agy_quota_finished(&mut self) {
        let Ok(res) = self.quota_agy_rx.try_recv() else { return };
        self.agy_refreshing = false;
        let at = prewarm::now();
        match res {
            Ok(arr) => {
                for i in 0..2 {
                    let slot = &mut self.quota.providers[i + 1];
                    match arr[i] {
                        Some(q) => {
                            slot.apply_quota(q, at);
                            if slot.refilled && !(self.panel_open && self.tab == TAB_QUOTA) {
                                self.refilled_ack = false;
                            }
                            native::log("quota-agy", &format!("{} five_pct={}; week_pct={}; five_reset={:?}; week_reset={:?}", agy::NAMES[i], q.five_pct, q.week_pct, q.five_reset, q.week_reset));
                        }
                        None => {
                            slot.apply_error("未返回此额度池", at);
                        }
                    }
                }
            }
            Err(e) => {
                for i in 0..2 {
                    self.quota.providers[i + 1].apply_error(&e, at);
                }
                native::log("quota-agy-err", &e);
            }
        }
        self.quota.updated_at = at;
        let _ = self.quota.save(&self.root);
        if !self.codex_refreshing && !self.agy_refreshing && self.status == "刷新中…" {
            self.set_status("刚刚更新", true, true);
        }
        self.schedule_refresh_timer();
        self.render_cap();
        self.redraw();
    }

    unsafe fn schedule_warm(&self, seconds: u64) {
        KillTimer(self.cap, WARM_TIMER);
        if self.warm_enabled {
            SetTimer(self.cap, WARM_TIMER, seconds.saturating_mul(1000).clamp(10, 2_000_000_000) as u32, None);
        }
    }

    unsafe fn toggle_codex(&mut self) {
        let on = !self.warm_enabled;
        if prewarm::save_enabled(&self.root, on).is_err() {
            native::log("prewarm", "无法保存开关");
            self.render_cap();
            self.redraw();
            return;
        }
        self.warm_enabled = on;
        self.warm_failures = 0;
        if !on {
            KillTimer(self.cap, WARM_TIMER);
            if let Some(c) = &self.warm_cancel { c.store(true, Ordering::Release); }
        } else if self.warm_cancel.is_none() {
            self.schedule_warm(0);
        }
        self.render_cap();
        self.redraw();
        native::log("prewarm", if on { "enabled" } else { "disabled" });
    }

    unsafe fn warm_tick(&mut self) {
        KillTimer(self.cap, WARM_TIMER);
        if !self.warm_enabled || self.warm_cancel.is_some() { return; }
        let stop = Arc::new(AtomicBool::new(false));
        self.warm_cancel = Some(stop.clone());
        let root = self.root.clone();
        let tx = self.warm_tx.clone();
        let cap = self.cap as usize;
        self.warm_worker = Some(thread::spawn(move || {
            let _ = tx.send(prewarm::run(&root, &stop));
            PostMessageW(cap as HWND, MSG_WARM, 0, 0);
        }));
    }

    unsafe fn warm_finished(&mut self) {
        let Ok(result) = self.warm_rx.try_recv() else { return };
        if let Some(worker) = self.warm_worker.take() { let _ = worker.join(); }
        let cancelled = self.warm_cancel.take().is_some_and(|s| s.load(Ordering::Acquire));
        if !self.warm_enabled { return; }
        if cancelled { self.schedule_warm(0); return; }
        let at = prewarm::now();
        match result {
            Ok(o) => {
                self.warm_failures = 0;
                self.quota.providers[0].apply_quota(o.to_provider_quota(), at);
                if self.quota.providers[0].refilled && !(self.panel_open && self.tab == TAB_QUOTA) {
                    self.refilled_ack = false;
                }
                self.quota.updated_at = at;
                let _ = self.quota.save(&self.root);
                native::log("prewarm", &format!("connected; five_used={}; week_used={}; reset={}; next={}; sent={}; early_reset={}", o.used, o.week, o.reset, o.due, o.sent, o.early_reset));
                if let Some(r) = o.receipt {
                    native::log("prewarm-receipt", &format!("session={}; exit=0; turn.completed; input_tokens={}; cached_input_tokens={}; output_tokens={}; time={}", r.id, r.input_tokens, r.cached_input_tokens, r.output_tokens, at));
                }
                self.schedule_warm(o.due.saturating_sub(at).max(1));
            }
            Err(e) => {
                self.warm_failures = self.warm_failures.saturating_add(1);
                self.quota.providers[0].apply_error(&e, at);
                self.quota.updated_at = at;
                let _ = self.quota.save(&self.root);
                native::log("prewarm", &e);
                if let Some(s) = prewarm::retry_delay(self.warm_failures) {
                    self.schedule_warm(s);
                }
            }
        }
        self.schedule_refresh_timer();
        self.render_cap();
        self.redraw();
    }

    unsafe fn schedule_agy(&self, seconds: u64) {
        KillTimer(self.cap, AGY_TIMER);
        if self.agy_mask != 0 {
            SetTimer(self.cap, AGY_TIMER, seconds.saturating_mul(1000).clamp(10, 2_000_000_000) as u32, None);
        }
    }

    unsafe fn toggle_agy(&mut self, i: usize) {
        let mask = self.agy_mask ^ (1 << i);
        if agy::save_enabled(&self.root, mask).is_err() {
            native::log("agy", "无法保存开关");
            return;
        }
        self.agy_mask = mask;
        if let Some(c) = &self.agy_cancel {
            c.store(true, Ordering::Release);
        } else if mask != 0 {
            self.schedule_agy(0);
        }
        if mask == 0 {
            KillTimer(self.cap, AGY_TIMER);
        }
        self.render_cap();
        self.redraw();
    }

    unsafe fn agy_tick(&mut self) {
        KillTimer(self.cap, AGY_TIMER);
        if self.agy_mask == 0 || self.agy_cancel.is_some() { return; }
        let stop = Arc::new(AtomicBool::new(false));
        self.agy_cancel = Some(stop.clone());
        let mask = self.agy_mask;
        let root = self.root.clone();
        let tx = self.agy_tx.clone();
        let cap = self.cap as usize;
        self.agy_worker = Some(thread::spawn(move || {
            let _ = tx.send(agy::run(&root, mask, &stop));
            PostMessageW(cap as HWND, MSG_AGY, 0, 0);
        }));
    }

    unsafe fn agy_finished(&mut self) {
        let Ok(results) = self.agy_rx.try_recv() else { return };
        if let Some(w) = self.agy_worker.take() { let _ = w.join(); }
        let cancelled = self.agy_cancel.take().is_some_and(|c| c.load(Ordering::Acquire));
        if self.agy_mask == 0 { return; }
        if cancelled { self.schedule_agy(0); return; }
        let at = prewarm::now();
        let mut next = at + 1800;
        for (i, r) in results {
            if self.agy_mask & (1 << i) == 0 { continue; }
            let slot = &mut self.quota.providers[i + 1];
            match r {
                Ok(o) => {
                    next = next.min(o.due);
                    slot.apply_quota(o.to_provider_quota(), at);
                    if slot.refilled && !(self.panel_open && self.tab == TAB_QUOTA) {
                        self.refilled_ack = false;
                    }
                    native::log("agy", &format!("{} connected; five_left={:.4}; week_left={:.4}; reset={:?}; due={}; sent={}", agy::NAMES[i], o.left, o.week, o.reset, o.due, o.receipt.is_some()));
                    if let Some(r) = o.receipt {
                        native::log("agy-receipt", &format!("{} session={}; exit=0; SUCCESS; input_tokens={}; cache_read_tokens={}; output_tokens={}; thinking_tokens={}; time={}", agy::NAMES[i], r.id, r.input_tokens, r.cache_read_tokens, r.output_tokens, r.thinking_tokens, at));
                    }
                }
                Err(e) => {
                    slot.apply_error(&e, at);
                    native::log("agy", &format!("{}: {}", agy::NAMES[i], e));
                }
            }
        }
        self.quota.updated_at = at;
        let _ = self.quota.save(&self.root);
        self.schedule_agy(next.saturating_sub(at).max(1));
        self.schedule_refresh_timer();
        self.render_cap();
        self.redraw();
    }

    unsafe fn run_sync(&mut self) {
        if self.busy { return; }
        self.busy = true;
        self.set_status("同步中…", false, false);
        self.redraw();
        let tx = self.tx.clone();
        let cap = self.cap as usize;
        let root = self.root.clone();
        thread::spawn(move || {
            let _ = tx.send(bank::get_remote(&root));
            PostMessageW(cap as HWND, MSG_SYNC, 0, 0);
        });
    }

    unsafe fn synced(&mut self) {
        if let Ok(result) = self.rx.try_recv() {
            self.busy = false;
            match result.and_then(|text| bank::accept_remote(&self.root, &text)) {
                Ok(items) => {
                    self.items = items;
                    self.scroll = 0;
                    self.set_status("同步完成", true, true);
                    native::log("sync", "GET verified; status shown");
                }
                Err(e) => {
                    self.set_status("同步失败，保留旧词库", false, true);
                    native::log("sync error", &e);
                }
            }
            self.redraw();
        }
    }

    unsafe fn right_cap(&mut self) {
        self.modal = true;
        self.hide();
        let menu = CreatePopupMenu();
        AppendMenuW(menu, MF_STRING, 1, wide("退出AI工具箱").as_ptr());
        let q = native::cursor();
        SetForegroundWindow(self.cap);
        let c = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY, q.x, q.y, 0, self.cap, null());
        DestroyMenu(menu);
        self.modal = false;
        if c == 1 { PostQuitMessage(0); }
    }

    unsafe fn wheel(&mut self, w: WPARAM) {
        if self.sheet.is_some(){return}
        let delta = ((w >> 16) as u16 as i16) as i32;
        if self.tab==TAB_QUOTA {
            self.menu=None;
            self.hover=Hit::None;
            self.scroll_target=(self.scroll_target as i32 - delta*48/120).clamp(0,render::max_scroll(&self.scheduler.pools) as i32) as usize;
            SetTimer(self.cap,SCROLL_TIMER,16,None);
            return;
        }
        if self.tab >= 3 {return;}
        let max = self.items.iter().filter(|x| x.stage == self.tab).count().saturating_sub(MAX_ROWS);
        if delta < 0 {
            self.scroll = (self.scroll + 1).min(max);
        } else {
            self.scroll = self.scroll.saturating_sub(1);
        }
        self.hover = Hit::None;
        self.redraw();
    }
}

unsafe extern "system" fn wnd(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if m==PICK {
        let owner=APP.with(|c|c.try_borrow().ok().and_then(|v|v.as_ref().filter(|a|a.modal && a.cap==h && w<3).map(|a|a.panel)));
        if let Some(owner)=owner {
            let result=native::pick_task(owner,l!=0);
            APP.with(|c|if let Some(a)=c.borrow_mut().as_mut(){a.picked(w,l!=0,result)});
        }
        return 0;
    }
    let handled = APP.with(|cell| {
        let Ok(mut cell) = cell.try_borrow_mut() else { return None; };
        let Some(a) = cell.as_mut() else { return None; };
        let cap = h == a.cap;
        match m {
            WM_MOUSEACTIVATE => return Some(MA_NOACTIVATE as isize),
            WM_NCHITTEST => return Some(HTCLIENT as isize),
            WM_ERASEBKGND => return Some(1),
            WM_PAINT => {
                let mut ps: PAINTSTRUCT = std::mem::zeroed();
                BeginPaint(h, &mut ps);
                EndPaint(h, &ps);
                return Some(0);
            }
            WM_MOUSEMOVE => {
                let (x, y) = native::coords(l);
                if cap {
                    if let Some((start_x, app_x)) = a.drag {
                        let q = native::cursor();
                        let dx = q.x - start_x;
                        if dx.abs() > 5 { a.dragged = true; a.hide(); }
                        if a.dragged {
                            a.x = (app_x + dx).clamp(a.bar.left + 5, (a.bar.right - CAP_W - 5).max(a.bar.left + 5));
                            a.render_cap();
                        }
                    } else {
                        a.hover_cap();
                    }
                } else {
                    a.move_panel(x, y);
                }
                return Some(0);
            }
            WM_MOUSELEAVE => {
                if cap { a.cap_hover = false; a.render_cap(); } else { a.hover = Hit::None; a.redraw(); }
                a.schedule_hide();
                return Some(0);
            }
            WM_LBUTTONDOWN => {
                if cap {
                    let p = native::cursor();
                    a.drag = Some((p.x, a.x));
                    a.dragged = false;
                    SetCapture(h);
                }
                return Some(0);
            }
            WM_LBUTTONUP => {
                let (x, y) = native::coords(l);
                if cap {
                    let moved = a.dragged;
                    a.drag = None;
                    a.dragged = false;
                    ReleaseCapture();
                    if moved {
                        a.remember_x = a.x;
                        let _ = bank::atomic(&a.root.join("capsule-x.txt"), &a.x.to_string());
                        a.ensure_cap();
                    } else {
                        a.open();
                    }
                } else {
                    a.click_panel(x, y);
                }
                return Some(0);
            }
            WM_RBUTTONUP => { if cap { a.right_cap(); } return Some(0); }
            WM_MOUSEWHEEL => { if !cap { a.wheel(w); } return Some(0); }
            WM_TIMER => {
                if cap {
                    match w {
                        TICK => {
                            let bar = native::taskbar();
                            if bar.left != a.bar.left || bar.right != a.bar.right || bar.top != a.bar.top || bar.bottom != a.bar.bottom {
                                a.place();
                            } else {
                                a.ensure_cap();
                            }
                        }
                        HIDE => {
                            let q = native::cursor();
                            let inside_cap = native::contains(native::rect(a.cap), q);
                            let inside_panel = a.panel_open && native::contains(native::rect(a.panel), q);
                            let elapsed = a.hide_start.map(|x| x.elapsed().as_millis() as u64).unwrap_or(350);
                            if a.sheet.is_some() {
                                a.cancel_hide();
                            } else if bank::should_hide(elapsed, inside_cap, inside_panel, a.modal) {
                                a.hide();
                                a.ensure_cap();
                            } else if inside_cap || inside_panel || a.modal {
                                a.cancel_hide();
                            }
                        }
                        TASK_TIMER => {
                            let sheet_changed=a.poll_sheet();
                            if a.scheduler.tick(prewarm::now()) || sheet_changed || a.wake!=a.scheduler.active() {
                                a.sync_tasks();
                            }
                        }
                        PULSE => a.render_cap(),
                        SCROLL_TIMER => {
                            let step=a.scroll.abs_diff(a.scroll_target).div_ceil(3);
                            if a.scroll<a.scroll_target {a.scroll+=step;} else {a.scroll-=step;}
                            if a.scroll==a.scroll_target {KillTimer(a.cap,SCROLL_TIMER);}
                            a.redraw();
                        }
                        WARM_TIMER => a.warm_tick(),
                        AGY_TIMER => a.agy_tick(),
                        REFRESH_TIMER => a.refresh_all_quotas(false),
                        RECOVER => {
                            if a.recovery_until.is_some_and(|until| Instant::now() < until) {
                                a.ensure_cap();
                            } else {
                                a.stop_recovery();
                            }
                        }
                        STATUS => {
                            if let Some(start) = a.status_start {
                                if start.elapsed().as_millis() >= STATUS_MS as u128 {
                                    KillTimer(a.cap, STATUS);
                                    a.status_start = None;
                                    a.status.clear();
                                    a.status_accent = false;
                                    a.redraw();
                                }
                            } else {
                                KillTimer(a.cap, STATUS);
                            }
                        }
                        _ => {}
                    }
                }
                return Some(0);
            }
            SHOW => { a.open(); return Some(0); }
            MSG_FOREGROUND => {
                a.ensure_cap();
                return Some(0);
            }
            MSG_SYNC => { a.synced(); return Some(0); }
            MSG_WARM => { a.warm_finished(); return Some(0); }
            MSG_AGY => { a.agy_finished(); return Some(0); }
            MSG_QUOTA_CODEX => { a.codex_quota_finished(); return Some(0); }
            MSG_QUOTA_AGY => { a.agy_quota_finished(); return Some(0); }
            WM_CLOSE => { if cap { PostQuitMessage(0); } else { a.hide(); } return Some(0); }
            WM_DESTROY => { if cap { if a.wake {native::release_wake_lock();a.wake=false;} PostQuitMessage(0); } return Some(0); }
            _ => {}
        }
        None
    });
    if let Some(v) = handled { v } else { DefWindowProcW(h, m, w, l) }
}

unsafe fn create_window(cls: &str, title: &str, w: i32, h: i32) -> HWND {
    let instance = GetModuleHandleW(null());
    let class = wide(cls);
    let wc = WNDCLASSW {
        lpfnWndProc: Some(wnd),
        hInstance: instance,
        lpszClassName: class.as_ptr(),
        hCursor: LoadCursorW(null_mut(), IDC_ARROW),
        hIcon: LoadIconW(instance, 101usize as *const u16),
        ..std::mem::zeroed()
    };
    RegisterClassW(&wc);
    CreateWindowExW(
        WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
        class.as_ptr(),
        wide(title).as_ptr(),
        WS_POPUP,
        0, 0, w, h,
        null_mut(), null_mut(), instance, null(),
    )
}

#[cfg(feature = "diagnostics")]
unsafe fn render_diagnostics(out_dir: &std::path::Path) -> R<String> {
    fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
    let root = bank::root();
    let doc_root = if root.join("PROMPTS.md").is_file() { root } else { std::path::PathBuf::from(".") };
    let prompts = bank::load(&doc_root)?;
    let benefits = BUILTIN_BENEFITS.to_vec();
    let now = prewarm::now();
    let mut mock_snap = QuotaSnapshot::empty();
    mock_snap.updated_at = now.saturating_sub(120);
    // 场景1：日常（Codex 偏快）
    mock_snap.providers[0].apply_quota(ProviderQuota { five_pct: 72, five_reset: Some(now + 6120), week_pct: 38, week_reset: Some(now + (quota::WEEK_SECS as f64 * 0.62) as u64) }, now);
    mock_snap.providers[1].apply_quota(ProviderQuota { five_pct: 47, five_reset: Some(now + 15900), week_pct: 86, week_reset: Some(now + (quota::WEEK_SECS as f64 * 0.99) as u64) }, now);
    mock_snap.providers[2].apply_quota(ProviderQuota { five_pct: 99, five_reset: Some(now + 15900), week_pct: 99, week_reset: Some(now + (quota::WEEK_SECS as f64 * 0.99) as u64) }, now);

    // 导出五页签截图
    for tab in 0..5 {
        let hover = if tab < 3 {
            render::displayed(&prompts, tab, 0).first().copied().map(Hit::Card).unwrap_or(Hit::None)
        } else if tab == TAB_BENEFITS {
            Hit::Benefit(1)
        } else {
            Hit::None
        };
        let status = if tab == TAB_QUOTA { "2分钟前" } else if tab == 0 { "已拼装并复制" } else { "" };
        let data = PanelData {
            items: &prompts,
            benefits: &benefits,
            tab,
            scroll: 0,
            hover,
            busy: false,
            status,
            status_accent: tab == 0,
            pools:&Default::default(), menu:None, auto:false,sheet:None,quota: &mock_snap,
            warm_enabled: [true, true, false],
            refilled_ack: false,
            now,
        };
        let mut s = render::panel(&data, native::local_weekday_reset)?;
        s.png(&out_dir.join(format!("diagnostic-tab-{tab}.png")))?;
    }

    // 额度异常 + 回血场景
    let mut err_snap = QuotaSnapshot::empty();
    err_snap.updated_at = now;
    err_snap.providers[0].apply_error("登录已过期", now);
    err_snap.providers[1].apply_quota(ProviderQuota { five_pct: 100, five_reset: None, week_pct: 91, week_reset: Some(now + (quota::WEEK_SECS as f64 * 0.55) as u64) }, now);
    err_snap.providers[1].refilled = true;
    err_snap.providers[2].apply_error("未找到 Antigravity 官方 CLI", now);
    let err_data = PanelData {
        items: &prompts,
        benefits: &benefits,
        tab: TAB_QUOTA,
        scroll: 0,
        hover: Hit::None,
        busy: false,
        status: "刚刚更新",
        status_accent: true,
        pools:&Default::default(), menu:None, auto:false,sheet:None,quota: &err_snap,
        warm_enabled: [true, true, false],
        refilled_ack: false,
        now,
    };
    let mut s = render::panel(&err_data, native::local_weekday_reset)?;
    s.png(&out_dir.join("diagnostic-quota-error-refill.png"))?;

    // 周额度临近重置「抓紧用」场景
    let mut surplus_snap = QuotaSnapshot::empty();
    surplus_snap.updated_at = now;
    surplus_snap.providers[0].apply_quota(ProviderQuota { five_pct: 100, five_reset: None, week_pct: 82, week_reset: Some(now + 20 * 3600) }, now);
    surplus_snap.providers[1].apply_quota(ProviderQuota { five_pct: 78, five_reset: Some(now + 7200), week_pct: 85, week_reset: Some(now + 5 * 86400) }, now);
    surplus_snap.providers[2].apply_quota(ProviderQuota { five_pct: 100, five_reset: None, week_pct: 100, week_reset: Some(now + 11 * 3600) }, now);
    let surplus_data = PanelData {
        items: &prompts,
        benefits: &benefits,
        tab: TAB_QUOTA,
        scroll: 0,
        hover: Hit::None,
        busy: false,
        status: "刚刚更新",
        status_accent: true,
        pools:&Default::default(), menu:None, auto:false,sheet:None,quota: &surplus_snap,
        warm_enabled: [true, true, true],
        refilled_ack: true,
        now,
    };
    let mut s = render::panel(&surplus_data, native::local_weekday_reset)?;
    s.png(&out_dir.join("diagnostic-quota-surplus.png"))?;

    // 导出五态胶囊灯
    for (name, st) in [
        ("active",CapsuleState::TaskActive),
        ("error", CapsuleState::Error),
        ("low", CapsuleState::Low),
        ("refilled", CapsuleState::Refilled),
        ("connected", CapsuleState::Connected),
        ("off", CapsuleState::Off),
    ] {
        let mut c = render::capsule(false, st)?;
        c.png(&out_dir.join(format!("diagnostic-capsule-{name}.png")))?;
    }
    Ok(format!("PASS diagnostics exported to {}", out_dir.display()))
}

#[cfg(feature = "diagnostics")]
unsafe fn live_quota_probe(out_path: &std::path::Path) -> R<String> {
    let root = bank::root();
    let stop = AtomicBool::new(false);
    let now = prewarm::now();
    let mut snap = QuotaSnapshot::empty();
    snap.updated_at = now;
    let mut lines = Vec::new();

    match prewarm::query_snapshot(&root, &stop) {
        Ok(q) => {
            lines.push(format!("Codex 5h={}% (reset={:?}) week={}% (reset={:?})", q.five_pct, q.five_reset, q.week_pct, q.week_reset));
            snap.providers[0].apply_quota(q, now);
        }
        Err(e) => {
            lines.push(format!("Codex ERROR={e}"));
            snap.providers[0].apply_error(&e, now);
        }
    }
    match agy::query_snapshot(&root, &stop) {
        Ok(arr) => {
            for i in 0..2 {
                if let Some(q) = arr[i] {
                    lines.push(format!("{} 5h={}% (reset={:?}) week={}% (reset={:?})", agy::NAMES[i], q.five_pct, q.five_reset, q.week_pct, q.week_reset));
                    snap.providers[i + 1].apply_quota(q, now);
                } else {
                    lines.push(format!("{} MISSING", agy::NAMES[i]));
                    snap.providers[i + 1].apply_error("未返回此额度池", now);
                }
            }
        }
        Err(e) => {
            lines.push(format!("AGY ERROR={e}"));
            snap.providers[1].apply_error(&e, now);
            snap.providers[2].apply_error(&e, now);
        }
    }

    let doc_root = if root.join("PROMPTS.md").is_file() { root } else { std::path::PathBuf::from(".") };
    let prompts = bank::load(&doc_root)?;
    let benefits = BUILTIN_BENEFITS.to_vec();
    let data = PanelData {
        items: &prompts,
        benefits: &benefits,
        tab: TAB_QUOTA,
        scroll: 0,
        hover: Hit::None,
        busy: false,
        status: "刚刚更新",
        status_accent: true,
        pools:&Default::default(), menu:None, auto:false,sheet:None,quota: &snap,
        warm_enabled: [false, false, false],
        refilled_ack: false,
        now,
    };
    let mut s = render::panel(&data, native::local_weekday_reset)?;
    s.png(out_path)?;
    Ok(lines.join(" | "))
}

pub(super) fn main() {
    unsafe {
        let args: Vec<_> = std::env::args().collect();
        if let Some(code)=task::diagnostics::entry(&bank::root(),&args){std::process::exit(code)}
        #[cfg(feature = "diagnostics")]
        if let Some(idx) = args.iter().position(|a| a == "--render-diagnostics") {
            let dir = args.get(idx + 1).map(std::path::PathBuf::from).unwrap_or_else(bank::root);
            let r = render_diagnostics(&dir);
            println!("{}", match &r { Ok(s) => s.clone(), Err(e) => format!("FAIL: {e}") });
            std::process::exit(if r.is_ok() { 0 } else { 1 });
        }
        #[cfg(feature = "diagnostics")]
        if let Some(idx) = args.iter().position(|a| a == "--live-quota-png") {
            let out = args.get(idx + 1).map(std::path::PathBuf::from).unwrap_or_else(|| bank::root().join("live-quota.png"));
            let r = live_quota_probe(&out);
            println!("{}", match &r { Ok(s) => s.clone(), Err(e) => format!("FAIL: {e}") });
            std::process::exit(if r.is_ok() { 0 } else { 1 });
        }
        #[cfg(feature = "diagnostics")]
        if args.iter().any(|a| a == "--prewarm-probe") {
            let r = prewarm::probe(&bank::root());
            native::log("prewarm-probe", &match &r {
                Ok(o) => format!("PASS official RPC; five_used={}; week_used={}; reset={}; week_reset={}", o.used, o.week, o.reset, o.week_reset),
                Err(e) => format!("FAIL {e}"),
            });
            std::process::exit(if r.is_ok() { 0 } else { 1 });
        }
        #[cfg(feature = "diagnostics")]
        if args.iter().any(|a| a == "--agy-probe") {
            let r = agy::probe(&bank::root());
            native::log("agy-probe", &match &r { Ok(o) => format!("PASS {o}"), Err(e) => format!("FAIL {e}") });
            std::process::exit(if r.is_ok() { 0 } else { 1 });
        }

        let instance_name=r"Local\HDC.PromptBox.RustV3";
        #[cfg(feature="diagnostics")]
        let instance_name=if args.iter().any(|s|s=="--isolated-diagnostics") {
            r"Local\HDC.PromptBox.IsolatedDiagnostics"
        } else {instance_name};
        let mutex = CreateMutexW(null(), 1, wide(instance_name).as_ptr());
        if mutex.is_null() { return; }
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if args.iter().any(|a| a == "--show") {
                let h = FindWindowW(wide(CAPS).as_ptr(), null());
                if !h.is_null() { PostMessageW(h, SHOW, 0, 0); }
            }
            CloseHandle(mutex);
            return;
        }

        let root = bank::root();
        let prompts = match bank::load(&root) {
            Ok(v) => v,
            Err(e) => {
                native::log("runtime", &format!("ERROR {e}"));
                CloseHandle(mutex);
                return;
            }
        };
        let cap = create_window(CAPS, "AI工具箱", CAP_W, CAP_H);
        let panel = create_window(PANEL, "AI工具箱", W, 436);
        if cap.is_null() || panel.is_null() {
            native::log("runtime", "ERROR native windows");
            CloseHandle(mutex);
            return;
        }
        let bar = native::taskbar();
        let x = fs::read_to_string(root.join("capsule-x.txt")).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(bar.right - 940);
        let (tx, rx) = mpsc::channel();
        let (warm_tx, warm_rx) = mpsc::channel();
        let (agy_tx, agy_rx) = mpsc::channel();
        let (quota_codex_tx, quota_codex_rx) = mpsc::channel();
        let (quota_agy_tx, quota_agy_rx) = mpsc::channel();
        let warm_enabled = prewarm::enabled(&root);
        let agy_mask = agy::enabled(&root);
        let quota = QuotaSnapshot::load(&root);
        let has_refilled = quota.providers.iter().any(|p| p.refilled);

        let ole=windows_sys::Win32::System::Ole::OleInitialize(null());
        let a = App {
            scheduler:task::Scheduler::load(&root),
            wake:false,pulse:None,menu:None,sheet:None,scroll_target:0,
            cap, panel,
            items: prompts,
            benefits: BUILTIN_BENEFITS.to_vec(),
            tab: 0,
            scroll: 0,
            panel_open: false,
            cap_hover: false,
            hover: Hit::None,
            modal: false,
            busy: false,
            status: String::new(),
            status_accent: false,
            status_start: None,
            drag: None,
            dragged: false,
            hide_start: None,
            bar, x, remember_x: x, y: bar.top,
            rx, tx,
            last_hit: None,
            cover_mode: CoverMode::Normal,
            recovery_until: None,
            root,
            quota,
            refilled_ack: !has_refilled,
            codex_refreshing: false,
            agy_refreshing: false,
            quota_codex_tx,
            quota_codex_rx,
            quota_agy_tx,
            quota_agy_rx,
            warm_enabled,
            warm_failures: 0,
            warm_cancel: None,
            warm_worker: None,
            warm_tx,
            warm_rx,
            agy_mask,
            agy_cancel: None,
            agy_worker: None,
            agy_tx,
            agy_rx,
        };
        APP.with(|c| *c.borrow_mut() = Some(a));
        APP.with(|c| {
            let mut c = c.borrow_mut();
            let a = c.as_mut().unwrap();
            a.place();
            a.sync_tasks();
            SetTimer(a.cap,TASK_TIMER,400,None);
            if a.warm_enabled { a.schedule_warm(0); }
            if a.agy_mask != 0 { a.schedule_agy(0); }
            #[cfg(feature = "diagnostics")]
            let freeze_quota = args.iter().any(|x| x == "--freeze-quota");
            #[cfg(not(feature = "diagnostics"))]
            let freeze_quota = false;
            // 启动时对未开启预热的一侧执行只读查询，避免与立即触发的预热线程重复拉起同一 CLI
            if !freeze_quota {
                a.refresh_quotas_selective(false, !a.warm_enabled, a.agy_mask != 3);
            }
            a.schedule_refresh_timer();
            #[cfg(feature = "diagnostics")]
            if let Some(idx) = args.iter().position(|x| x == "--open-model-sheet") {
                if let (Some(pool), Some(spec)) = (args.get(idx + 1).and_then(|s| s.parse::<usize>().ok()).filter(|&p| p < 3), args.get(idx + 2)) {
                    if let Ok((repo, spec_path)) = task::Scheduler::validate_spec_path(std::path::Path::new(spec)) {
                        a.tab = TAB_QUOTA;
                        a.model_sheet(pool, sheet::DraftTarget::NewSpec { repo, spec: spec_path });
                    }
                }
            }
            if args.iter().any(|x| x == "--show") { a.open(); }
        });

        CAP_FOR_EVENT.store(cap as isize, Ordering::Relaxed);
        let hook = SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, null_mut(), Some(foreground_event), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS);
        SetTimer(cap, TICK, 850, None);
        native::log("runtime", &format!("RUNNING H-CUE; pid={}; five_tabs; foreground_hook={}; native layered", std::process::id(), !hook.is_null()));

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        CAP_FOR_EVENT.store(0, Ordering::Relaxed);
        if !hook.is_null() { UnhookWinEvent(hook); }
        for t in [TICK, HIDE, STATUS, RECOVER, WARM_TIMER, AGY_TIMER, REFRESH_TIMER,TASK_TIMER,PULSE,SCROLL_TIMER] {
            KillTimer(cap, t);
        }
        APP.with(|c| {
            if let Some(a) = c.borrow_mut().as_mut() {
                a.scheduler.shutdown();
                if a.wake {
                    let ok=native::release_wake_lock();
                    native::log("wake",&format!("exit system_required=false success={ok}"));
                    a.wake=false;
                }
                if let Some(s) = &a.warm_cancel { s.store(true, Ordering::Release); }
                if let Some(s) = &a.agy_cancel { s.store(true, Ordering::Release); }
                if let Some(w) = a.warm_worker.take() { let _ = w.join(); }
                if let Some(w) = a.agy_worker.take() { let _ = w.join(); }
            }
        });
        DestroyWindow(panel);
        DestroyWindow(cap);
        if ole>=0 {windows_sys::Win32::System::Ole::OleUninitialize();}
        ReleaseMutex(mutex);
        CloseHandle(mutex);
    }
}
}
