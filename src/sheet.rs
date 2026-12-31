//! Drill-down views use the existing flyout. Rows capture stable IDs, never queue indexes.
use super::*;
use native::local_time;
use serde_json::json;
use task::{
    models::{self, ModelOption},
    sessions::Session,
    trace,
};

#[derive(Clone)]
pub enum DraftTarget {
    NewSpec {
        repo: std::path::PathBuf,
        spec: std::path::PathBuf,
    },
    Resume {
        session: Session,
        old: Option<String>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DraftView {
    Summary,
    PickModel,
    PickEffort,
}

struct ModelDraft {
    target: DraftTarget,
    models: Vec<ModelOption>,
    model_idx: usize,
    effort_idx: usize,
    view: DraftView,
    loading: bool,
    error: Option<String>,
}

#[derive(Clone, Default)]
pub enum Act {
    #[default]
    None,
    Close,
    Page(i32),
    Enable(bool),
    Scan(Option<String>),
    Filter,
    Select(Session, Option<String>),
    OpenModelPicker,
    OpenEffortPicker,
    ChooseModel(usize),
    ChooseEffort(usize),
    BackToDraft,
    ReloadModels,
    ConfirmDraft,
    RepickSpec,
    Retry(String),
    Copy(String),
    Log(String),
    ConfirmDrop(String),
    Drop(String),
}

pub struct Sheet {
    pool: usize,
    title: String,
    hint: String,
    rows: Vec<(String, String, Act)>,
    page: usize,
    buttons: Vec<(String, Act)>,
    scan: Option<(thread::JoinHandle<R<Vec<Session>>>, Arc<AtomicBool>, Option<String>)>,
    model_scan: Option<(thread::JoinHandle<R<Vec<ModelOption>>>, Arc<AtomicBool>)>,
    draft: Option<ModelDraft>,
}

impl Drop for Sheet {
    fn drop(&mut self) {
        if let Some((_, cancel, _)) = &self.scan {
            cancel.store(true, Ordering::Release);
        }
        if let Some((_, cancel)) = &self.model_scan {
            cancel.store(true, Ordering::Release);
        }
    }
}

impl Sheet {
    fn new(pool: usize, title: &str, hint: &str) -> Self {
        Self {
            pool,
            title: title.into(),
            hint: hint.into(),
            page: 0,
            rows: vec![],
            buttons: vec![],
            scan: None,
            model_scan: None,
            draft: None,
        }
    }
    fn button(&mut self, name: &str, a: Act) {
        self.buttons.push((name.into(), a));
    }
    fn row(&mut self, text: &str, sub: &str, a: Act) {
        self.rows.push((text.into(), sub.into(), a));
    }
    pub fn binding(&self) -> Option<String> {
        self.rows.iter().find_map(|(_, _, a)| match a {
            Act::Select(_, Some(id)) => Some(id.clone()),
            _ => None,
        })
    }
    pub fn hit(&self, x: i32, y: i32) -> Hit {
        let y = y - render::HEADER;
        if (346..416).contains(&x) && (8..40).contains(&y) {
            return Hit::Sheet(9);
        }
        if (18..418).contains(&x) && (64..274).contains(&y) {
            return Hit::Sheet(((y - 64) / 42) as usize);
        }
        if (18..418).contains(&x) && (282..318).contains(&y) {
            return Hit::Sheet(5 + ((x - 18) / 134) as usize);
        }
        Hit::None
    }
    fn buttons(&self) -> Vec<(String, Act)> {
        let mut b = self.buttons.clone();
        if self.rows.len() > 5 {
            b.truncate(1);
            b.push(("上一页".into(), Act::Page(-1)));
            b.push(("下一页".into(), Act::Page(1)));
        }
        b
    }
    fn action(&self, n: usize) -> Act {
        match n {
            9 => {
                if self
                    .draft
                    .as_ref()
                    .is_some_and(|d| d.view != DraftView::Summary)
                {
                    Act::BackToDraft
                } else {
                    Act::Close
                }
            }
            0..=4 => self
                .rows
                .get(n + self.page * 5)
                .map(|v| v.2.clone())
                .unwrap_or_default(),
            _ => self
                .buttons()
                .get(n - 5)
                .map(|v| v.1.clone())
                .unwrap_or_default(),
        }
    }
    fn rebuild_draft_view(&mut self) {
        let Some(d) = &self.draft else { return };
        self.rows.clear();
        self.buttons.clear();
        self.page = 0;

        let target_hint = match &d.target {
            DraftTarget::NewSpec { repo, spec } => {
                let doc = spec.file_name().unwrap_or_default().to_string_lossy();
                let proj = repo.file_name().unwrap_or_default().to_string_lossy();
                format!("{doc}  ·  {proj}")
            }
            DraftTarget::Resume { session, .. } => {
                format!("{}  ·  {}", session.project_name(), session.display_title())
            }
        };

        match d.view {
            DraftView::Summary => {
                self.title = match &d.target {
                    DraftTarget::NewSpec { .. } => "预约新任务".into(),
                    DraftTarget::Resume { old: Some(_), .. } => "绑定原对话".into(),
                    DraftTarget::Resume { old: None, .. } => "预约续跑".into(),
                };
                self.hint = target_hint;
                if d.loading {
                    self.rows
                        .push(("正在读取可用模型与思考强度…".into(), "从官方客户端实时拉取".into(), Act::None));
                    return;
                }
                if let Some(err) = &d.error {
                    self.rows.push((err.clone(), "请确认客户端已登录并可用".into(), Act::None));
                    self.buttons.push(("重新拉取".into(), Act::ReloadModels));
                    return;
                }
                let Some(m) = d.models.get(d.model_idx) else {
                    self.rows.push(("暂无可用模型".into(), String::new(), Act::None));
                    self.buttons.push(("重新拉取".into(), Act::ReloadModels));
                    return;
                };
                let effort_label = m
                    .efforts
                    .get(d.effort_idx)
                    .map(|e| e.label.as_str())
                    .unwrap_or("默认");
                self.rows.push((
                    format!("模型   ·   {}", m.label),
                    format!("共 {} 个可用模型 · 点击切换", d.models.len()),
                    Act::OpenModelPicker,
                ));
                if m.efforts.len() > 1 {
                    self.rows.push((
                        format!("思考强度   ·   {effort_label}"),
                        "点击切换当前模型支持的思考档位".into(),
                        Act::OpenEffortPicker,
                    ));
                } else {
                    self.rows.push((
                        format!("思考强度   ·   {effort_label}"),
                        "该模型使用内置思考配置".into(),
                        Act::None,
                    ));
                }
                let mode_note = match &d.target {
                    DraftTarget::NewSpec { .. } => "在隔离临时副桌执行并本地提交，不改主目录",
                    DraftTarget::Resume { old: Some(_), .. } => "绑定原对话并记录本次所选模型",
                    DraftTarget::Resume { old: None, .. } => "额度回满 2 分钟后在原项目继续该对话",
                };
                self.rows.push(("执行方式".into(), mode_note.into(), Act::None));
                if let DraftTarget::Resume{session,..}=&d.target {
                    self.rows.push(("原客户端占用时，需保持以下设置才能接力".into(),
                        models::format_task_model(&session.model,&session.effort),Act::None));
                }
                let confirm_label = match &d.target {
                    DraftTarget::Resume { old: Some(_), .. } => "确认绑定",
                    _ => "确认预约",
                };
                self.buttons.push((confirm_label.into(), Act::ConfirmDraft));
                self.buttons.push(("刷新模型".into(), Act::ReloadModels));
            }
            DraftView::PickModel => {
                self.title = "选择模型".into();
                self.hint = target_hint;
                for (idx, m) in d.models.iter().enumerate() {
                    let selected = if idx == d.model_idx { "当前已选" } else { "点击选择" };
                    let sub = if m.efforts.len() > 1 {
                        let list = m
                            .efforts
                            .iter()
                            .map(|e| e.label.as_str())
                            .collect::<Vec<_>>()
                            .join(" / ");
                        format!("{selected} · {list}")
                    } else {
                        selected.to_string()
                    };
                    self.rows.push((m.label.clone(), sub, Act::ChooseModel(idx)));
                }
                self.buttons.push(("返回确认".into(), Act::BackToDraft));
            }
            DraftView::PickEffort => {
                self.title = "选择思考强度".into();
                if let Some(m) = d.models.get(d.model_idx) {
                    self.hint = m.label.clone();
                    for (idx, e) in m.efforts.iter().enumerate() {
                        let sub = if idx == d.effort_idx { "当前已选" } else { "点击选择" };
                        self.rows
                            .push((e.label.clone(), sub.into(), Act::ChooseEffort(idx)));
                    }
                }
                self.buttons.push(("返回确认".into(), Act::BackToDraft));
            }
        }
    }
    pub unsafe fn draw(&self, b: &mut render::Surface, h: Hit) {
        let text = 0xf5f6f9;
        let muted = 0xabb3c2;
        let cyan = 0x75d4eb;
        let title = if self.rows.len() > 5 {
            format!(
                "{}   {}/{}",
                self.title,
                self.page + 1,
                self.rows.len().div_ceil(5)
            )
        } else {
            self.title.clone()
        };
        b.text(&title, 22, 8, 315, 30, 16, true, text, false);
        b.text(
            "返回",
            346,
            8,
            70,
            30,
            13,
            false,
            if h == Hit::Sheet(9) { text } else { cyan },
            true,
        );
        b.text(&self.hint, 22, 37, 392, 22, 12, false, muted, false);
        for (j, (line, sub, a)) in self.rows.iter().skip(self.page * 5).take(5).enumerate() {
            let y = 64 + j as i32 * 42;
            let active = !matches!(a, Act::None);
            if active {
                b.round(
                    18,
                    y,
                    400,
                    39,
                    6.,
                    if h == Hit::Sheet(j) { 0x39414d } else { 0x2d323c },
                );
            }
            b.text(
                line,
                26,
                y + 1,
                366,
                if sub.is_empty() { 36 } else { 20 },
                13,
                false,
                text,
                false,
            );
            if !sub.is_empty() {
                b.text(sub, 26, y + 20, 366, 17, 11, false, muted, false);
            }
            if active {
                b.text("›", 392, y, 20, 37, 17, false, cyan, true);
            }
        }
        for (j, (label, _)) in self.buttons().iter().enumerate() {
            let x = 18 + j as i32 * 134;
            b.round(
                x,
                282,
                127,
                34,
                7.,
                if h == Hit::Sheet(5 + j) {
                    0x43515d
                } else if j == 0 {
                    0x344b57
                } else {
                    0x30343e
                },
            );
            b.text(
                label,
                x,
                282,
                127,
                34,
                13,
                false,
                if j == 0 { cyan } else { text },
                true,
            );
        }
    }
}

impl App {
    pub fn auto_sheet(&mut self, p: usize) {
        let on = self.scheduler.since != 0;
        let mut s = Sheet::new(p, "自动续跑", "只跟踪开启以后发生的额度中断");
        s.row(
            "仅处理当前账号中明确因额度耗尽而失败的对话",
            "额度恢复后在原目录继续，沿用最近选定的模型。",
            Act::None,
        );
        s.row(
            "不会接管主动停止、等待确认或状态不明的对话",
            "占用时优先交给原客户端，设置不符则等待。",
            Act::None,
        );
        s.row(
            "关闭后撤销未发出的自动预约",
            "手动预约和正在执行的任务会保留。",
            Act::None,
        );
        s.button(
            if on { "关闭自动续跑" } else { "开启自动续跑" },
            Act::Enable(!on),
        );
        self.sheet = Some(s);
    }

    pub fn scan_sheet(&mut self, p: usize, old: Option<String>, dir: Option<std::path::PathBuf>) {
        let mut s = Sheet::new(p, "续跑对话", "正在读取最近 7 天会话…");
        let root = self.root.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let previous=old.as_ref().and_then(|id|self.scheduler.pools[p].iter().find(|t|&t.id==id)).cloned();
        s.scan = Some((
            thread::spawn(move || match previous {
                Some(t)=>task::sessions::rebind_list(&root,&t,&flag),
                None=>task::sessions::list(&root,p,None,dir.as_deref(),&flag),
            }),
            stop,
            old,
        ));
        self.sheet = Some(s);
    }

    pub fn pick_error_sheet(&mut self, p: usize, reason: &str) {
        let mut s = Sheet::new(p, "无法预约该文档", reason);
        let detail = if reason.contains("Git") {
            "新任务会在独立临时分支中执行，请选择 Git 仓库目录里的 .md 文档。"
        } else {
            "请确认选择的是有效的 .md 任务文档，且所在目录可访问。"
        };
        let [l1, l2] = render::preview_lines(detail, |line| line.chars().count() <= 27);
        s.row(&l1, &l2, Act::None);
        s.button("重新选择 .md", Act::RepickSpec);
        s.button("关闭", Act::Close);
        self.sheet = Some(s);
    }

    pub fn model_sheet(&mut self, p: usize, target: DraftTarget) {
        let mut s = Sheet::new(p, "预约确认", "正在读取可用模型…");
        let root = self.root.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        s.draft = Some(ModelDraft {
            target,
            models: Vec::new(),
            model_idx: 0,
            effort_idx: 0,
            view: DraftView::Summary,
            loading: true,
            error: None,
        });
        s.rebuild_draft_view();
        s.model_scan = Some((
            thread::spawn(move || models::list(&root, p, &flag)),
            stop,
        ));
        self.sheet = Some(s);
    }

    pub fn poll_sheet(&mut self) -> bool {
        let Some(s) = self.sheet.as_mut() else {
            return false;
        };
        let mut changed = false;
        if s.scan.as_ref().is_some_and(|x| x.0.is_finished()) {
            let (worker, _, old) = s.scan.take().unwrap();
            match worker.join() {
                Ok(Ok(list)) => {
                    s.hint = if list.is_empty() {
                        "最近 7 天未找到可续跑对话"
                    } else {
                        "中断优先 · 最近 7 天 · 选择后确认模型"
                    }
                    .into();
                    for x in list {
                        let title = x.display_title();
                        let sub = format!(
                            "{}   ·   {}   ·   {}",
                            x.project_name(),
                            x.state,
                            local_time(x.at)
                        );
                        s.row(
                            &title,
                            &sub,
                            if x.bindable() {
                                Act::Select(x, old.clone())
                            } else {
                                Act::None
                            },
                        );
                    }
                }
                _ => s.hint = "读取失败，请确认客户端可用并已登录".into(),
            }
            if old.is_none(){s.button("按目录筛选", Act::Filter);}
            changed = true;
        }
        if s.model_scan.as_ref().is_some_and(|x| x.0.is_finished()) {
            let (worker, _) = s.model_scan.take().unwrap();
            let pool = s.pool;
            let pref = self.scheduler.prefs[pool].clone();
            if let Some(d) = s.draft.as_mut() {
                d.loading = false;
                match worker.join() {
                    Ok(Ok(list)) => {
                        let pref=match &d.target {
                            DraftTarget::Resume {session,..} if !session.model.is_empty()=>models::ModelPref{model:session.model.clone(),effort:session.effort.clone()},
                            _=>pref,
                        };
                        let (mi, ei) = models::pick_initial(&list, &pref);
                        d.models = list;
                        d.model_idx = mi;
                        d.effort_idx = ei;
                        d.error = None;
                    }
                    Ok(Err(e)) => {
                        d.models.clear();
                        d.error = Some(e);
                    }
                    Err(_) => {
                        d.models.clear();
                        d.error = Some("模型列表读取异常".into());
                    }
                }
            }
            s.rebuild_draft_view();
            changed = true;
        }
        changed
    }

    pub fn detail_sheet(&mut self, p: usize, id: &str) {
        let task = self.scheduler.pools[p].iter().find(|t| t.id == id);
        let hist = trace::read(&self.root, id).unwrap_or_default();
        let a = trace::recent(&hist);
        let status = task
            .map(|t| t.label())
            .or_else(|| hist["summary"].as_str())
            .unwrap_or("无执行记录");
        let target_title = task
            .map(|t| {
                if !t.title.is_empty() {
                    format!("{}  ·  {}", t.name(), t.title)
                } else {
                    t.name()
                }
            })
            .unwrap_or_default();
        let mut s = Sheet::new(p, status, &target_title);
        let advice = trace::advice(if status == "顺延待发" {
            "等额度恢复"
        } else {
            status
        });
        let [first, second] = render::preview_lines(advice, |line| line.chars().count() <= 27);
        s.row(&first, &second, Act::None);
        let due = task
            .map(|t| t.fire_at)
            .or_else(|| a["scheduled"].as_u64())
            .unwrap_or(0);
        let model_info = task
            .map(|t| models::format_task_model(&t.model, &t.effort))
            .unwrap_or_else(|| "客户端默认".into());
        s.row(
            &format!("模型   {model_info}"),
            &format!("预约   {}", local_time(due)),
            Act::None,
        );
        let events = a["events"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|v| {
                format!(
                    "{}   {}",
                    local_time(v[0].as_u64().unwrap_or(0))
                        .split_whitespace()
                        .last()
                        .unwrap_or(""),
                    v[1].as_str().unwrap_or("")
                )
            })
            .collect::<Vec<_>>();
        for pair in events[events.len().saturating_sub(6)..].chunks(2) {
            s.row(&pair.join("     →     "), "", Act::None);
        }
        if let Some(t) = task {
            if t.status == task::Status::Paused && t.summary == trace::NEED_BIND && p == 0 {
                s.button("绑定原对话", Act::Scan(Some(id.into())));
            } else if t.can_retry() {
                s.button("复核并重试", Act::Retry(id.into()));
            } else if t.status == task::Status::Paused && t.worktree_path.is_some() {
                s.button("丢弃副桌", Act::ConfirmDrop(id.into()));
            }
        }
        let session = task
            .map(|t| t.session.as_str())
            .or_else(|| a["session"].as_str())
            .filter(|s| task::sessions::valid(s))
            .unwrap_or("");
        let info = task::diagnostics::query(&self.root, "diagnose_failure", &json!({"id": id}))
            .unwrap_or_else(|_| {
                json!({"task": id, "status": status, "due": due, "session": session, "advice": advice})
            });
        s.button(
            "复制排查信息",
            Act::Copy(format!(
                "请排查这条 H-Cue 任务，先核实是否已发送，勿重复执行。\n{info}"
            )),
        );
        if self
            .root
            .join("task-logs")
            .join(format!("{id}.log"))
            .is_file()
        {
            s.button("查看本机日志", Act::Log(id.into()));
        }
        self.sheet = Some(s);
    }

    pub unsafe fn sheet_click(&mut self, n: usize) -> R<()> {
        let Some(s) = self.sheet.as_mut() else {
            return Ok(());
        };
        let p = s.pool;
        match s.action(n) {
            Act::Close => self.sheet = None,
            Act::Page(delta) => {
                s.page = s
                    .page
                    .saturating_add_signed(delta as isize)
                    .min(s.rows.len().saturating_sub(1) / 5);
            }
            Act::Enable(on) => {
                self.scheduler.auto(on, prewarm::now())?;
                self.sheet = None;
            }
            Act::Scan(old) => self.scan_sheet(p, old, None),
            Act::Select(x, old) => {
                self.model_sheet(p, DraftTarget::Resume { session: x, old });
            }
            Act::OpenModelPicker => {
                if let Some(d) = s.draft.as_mut() {
                    d.view = DraftView::PickModel;
                }
                s.rebuild_draft_view();
            }
            Act::OpenEffortPicker => {
                if let Some(d) = s.draft.as_mut() {
                    d.view = DraftView::PickEffort;
                }
                s.rebuild_draft_view();
            }
            Act::ChooseModel(idx) => {
                if let Some(d) = s.draft.as_mut() {
                    if idx < d.models.len() {
                        if d.model_idx != idx {
                            d.model_idx = idx;
                            d.effort_idx = d.models[idx].default_effort_idx;
                        }
                        d.view = DraftView::Summary;
                    }
                }
                s.rebuild_draft_view();
            }
            Act::ChooseEffort(idx) => {
                if let Some(d) = s.draft.as_mut() {
                    if d.models.get(d.model_idx).is_some_and(|m| idx < m.efforts.len()) {
                        d.effort_idx = idx;
                        d.view = DraftView::Summary;
                    }
                }
                s.rebuild_draft_view();
            }
            Act::BackToDraft => {
                if let Some(d) = s.draft.as_mut() {
                    d.view = DraftView::Summary;
                }
                s.rebuild_draft_view();
            }
            Act::ReloadModels => {
                if let Some(target) = s.draft.as_ref().map(|d| d.target.clone()) {
                    self.model_sheet(p, target);
                }
            }
            Act::RepickSpec => {
                self.sheet = None;
                self.cancel_hide();
                self.modal = true;
                PostMessageW(self.cap, PICK, p, 1);
            }
            Act::ConfirmDraft => {
                let (target, model, effort) = {
                    let Some(d) = s.draft.as_ref() else {
                        return Ok(());
                    };
                    let Some(m) = d.models.get(d.model_idx) else {
                        return Err("请先选择模型".into());
                    };
                    let (model, effort) = m.resolve_selection(d.effort_idx);
                    (d.target.clone(), model, effort)
                };
                match target {
                    DraftTarget::NewSpec { spec, .. } => {
                        let at = task::trigger(self.quota.providers[p].quota, prewarm::now())?;
                        self.scheduler
                            .add_with_model(p, &spec, true, at, &model, &effort)?;
                        self.sheet = None;
                        self.set_status("已预约，回满 2 分钟后执行", true, true);
                    }
                    DraftTarget::Resume { session, old } => {
                        let at = if old.is_some() {
                            0
                        } else {
                            task::trigger(self.quota.providers[p].quota, prewarm::now())?
                        };
                        self.scheduler.bind(
                            p,
                            &session,
                            &session.cwd,
                            at,
                            old.as_deref(),
                            &model,
                            &effort,
                        )?;
                        self.sheet = None;
                        self.set_status(
                            if old.is_some() {
                                "已绑定原对话"
                            } else {
                                "已预约，回满 2 分钟后执行"
                            },
                            true,
                            true,
                        );
                    }
                }
            }
            Act::Filter => {
                self.modal = true;
                PostMessageW(self.cap, PICK, p, 0);
            }
            Act::Copy(info) => {
                native::clipboard(self.panel, &info)?;
                self.set_status("排查信息已复制", true, true);
            }
            Act::Log(id) => {
                if !trace::safe_id(&id) {
                    return Err("日志编号错误".into());
                }
                let log = self.root.join("task-logs").join(format!("{id}.log"));
                if !log.is_file() {
                    return Err("日志已清理".into());
                }
                std::process::Command::new("notepad.exe")
                    .arg(log)
                    .spawn()
                    .map_err(|_| "无法打开本机日志")?;
            }
            Act::Retry(id) => {
                self.scheduler.retry(p, &id)?;
                self.sheet = None;
            }
            Act::ConfirmDrop(id) => {
                let mut confirm = Sheet::new(
                    p,
                    "丢弃临时副桌？",
                    "未提交的文件和改动将永久丢失。仅清除任务行可保留现场。",
                );
                confirm.button("保留现场", Act::Close);
                confirm.button("确认丢弃", Act::Drop(id));
                self.sheet = Some(confirm);
            }
            Act::Drop(id) => {
                self.scheduler.discard(p, &id)?;
                self.sheet = None;
            }
            Act::None => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn advice_lines_respect_chinese_punctuation_wrapping() {
        for reason in [
            trace::BUSY,
            "占用，稍后复核",
            "运行服务不可用，未提交",
            "登录已过期",
            "原对话已有变化",
            trace::NEED_BIND,
            "本轮完成",
            "副桌未清理，请检查未提交改动",
            "未知原因",
        ] {
            let advice = trace::advice(reason);
            let [l1, l2] = render::preview_lines(advice, |line| line.chars().count() <= 27);
            assert!(!l1.is_empty());
            assert!(
                !l2.starts_with(['。', '，', '、', '；', '：', '！', '？']),
                "reason={reason} l1={l1} l2={l2}"
            );
            assert!(
                !l2.ends_with('…'),
                "advice should fit in two lines without truncation: {advice}"
            );
        }
    }

    #[test]
    fn draft_sheet_switches_model_and_effort_cleanly() {
        let mut s = Sheet::new(1, "预约确认", "");
        let models = models::parse_agy_models(
            "gemini-4-neon-low\tGemini Neon (Low)\ngemini-4-neon-high\tGemini Neon (High)\ngemini-pro-orchestrator-neon\tOrchestrator (Neon)\n",
            1,
        )
        .unwrap();
        s.draft = Some(ModelDraft {
            target: DraftTarget::NewSpec {
                repo: std::path::PathBuf::from(r"C:\repo\H-Cue"),
                spec: std::path::PathBuf::from(r"C:\repo\H-Cue\task.md"),
            },
            models,
            model_idx: 0,
            effort_idx: 1,
            view: DraftView::Summary,
            loading: false,
            error: None,
        });
        s.rebuild_draft_view();
        assert_eq!(s.title, "预约新任务");
        assert!(s.rows[0].0.contains("Gemini Neon"));
        assert!(s.rows[1].0.contains("High"));
        assert!(matches!(s.buttons[0].1, Act::ConfirmDraft));
    }
}
