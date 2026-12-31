//! Pure quota model, burn-rate pacing, smart router, and capsule state machine.
use crate::{atomic, R};
use serde_json::{json, Value};
use std::{fs, path::Path};

pub const FIVE_SECS: u64 = 5 * 3600;
pub const WEEK_SECS: u64 = 7 * 24 * 3600;
pub const STALE_SECS: u64 = 180;
pub const PACE_FAST_GAP: f64 = 15.0;
pub const WEEK_USABLE_FACTOR: f64 = 0.7;
pub const LOW_THRESHOLD_PCT: u8 = 15;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProviderId {
    Codex = 0,
    Gemini = 1,
    Claude = 2,
}

impl ProviderId {
    pub const ALL: [ProviderId; 3] = [ProviderId::Codex, ProviderId::Gemini, ProviderId::Claude];

    pub fn index(self) -> usize {
        self as usize
    }

    pub fn name(self) -> &'static str {
        match self {
            ProviderId::Codex => "Codex",
            ProviderId::Gemini => "Gemini",
            ProviderId::Claude => "Claude",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            ProviderId::Codex => "codex",
            ProviderId::Gemini => "gemini",
            ProviderId::Claude => "claude",
        }
    }

    /// 1 个完整周额度大致对应的 5 小时满血窗口数量
    pub fn week_to_five_ratio(self) -> f64 {
        match self {
            ProviderId::Codex => 5.5,
            ProviderId::Gemini => 4.0,
            ProviderId::Claude => 2.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProviderQuota {
    pub five_pct: u8,
    pub five_reset: Option<u64>,
    pub week_pct: u8,
    pub week_reset: Option<u64>,
}

/// Codex 官方口径为 usedPercent（已用比例 0..=100）
pub fn codex_remaining_pct(used_percent: f64) -> u8 {
    (100.0 - used_percent).round().clamp(0.0, 100.0) as u8
}

/// Antigravity（Gemini / Claude）官方口径为 remaining_fraction（剩余比例 0..=1）
pub fn agy_remaining_pct(remaining_fraction: f64) -> u8 {
    (remaining_fraction * 100.0).round().clamp(0.0, 100.0) as u8
}

/// 5 小时窗口倒计时大白话文本
pub fn format_five_countdown(five_pct: u8, reset: Option<u64>, now: u64) -> String {
    let Some(t) = reset else {
        return if five_pct >= 100 { "已满血".into() } else { "待更新".into() };
    };
    if t <= now {
        return if five_pct >= 100 { "已满血".into() } else { "即将重置".into() };
    }
    let mins = t.saturating_sub(now).div_ceil(60);
    let h = mins / 60;
    let m = mins % 60;
    if h == 0 {
        format!("{m}m 后回满")
    } else if m == 0 {
        format!("{h}h 后回满")
    } else {
        format!("{h}h {m}m 后回满")
    }
}

/// 周窗口 7 天总周期的剩余时间百分比（0.0..=100.0）
pub fn week_time_left_pct(reset: Option<u64>, now: u64) -> Option<f64> {
    let t = reset?;
    let remain = t.saturating_sub(now) as f64;
    Some((remain / WEEK_SECS as f64 * 100.0).clamp(0.0, 100.0))
}

/// 周剩余比例落后剩余时间比例 >= 15 个百分点判定为偏快
pub fn is_pace_fast(week_pct: u8, time_left_pct: Option<f64>) -> bool {
    match time_left_pct {
        Some(left) => (left - week_pct as f64) >= PACE_FAST_GAP,
        None => false,
    }
}

/// 剩余周时间按现实可用 5 小时窗口上限估算已难以花完剩余周额度时，提示抓紧用
pub fn is_pace_surplus(id: ProviderId, q: &ProviderQuota, now: u64) -> bool {
    let Some(wr) = q.week_reset.filter(|&t| t > now) else {
        return false;
    };
    if q.week_pct == 0 || is_low_pool(q) || is_pace_fast(q.week_pct, week_time_left_pct(q.week_reset, now)) {
        return false;
    }
    let needed_five = (q.week_pct as f64 / 100.0) * id.week_to_five_ratio();
    let current_five = q.five_pct as f64 / 100.0;
    let next_open = match q.five_reset {
        Some(fr) if fr > now => fr,
        _ => now.saturating_add(FIVE_SECS),
    };
    let future_windows = wr.saturating_sub(next_open) as f64 / FIVE_SECS as f64;
    let usable_five = current_five + future_windows * WEEK_USABLE_FACTOR;
    needed_five > usable_five
}

pub fn is_low_pool(q: &ProviderQuota) -> bool {
    q.five_pct <= LOW_THRESHOLD_PCT || q.week_pct <= LOW_THRESHOLD_PCT
}

/// 将底层错误消息翻译为终端用户可读的简短大白话
pub fn plain_error_reason(raw: &str) -> &'static str {
    let lower = raw.to_ascii_lowercase();
    if raw.contains("未找到") || raw.contains("请先安装") || raw.contains("无法启动") || raw.contains("not found") {
        "未安装 CLI"
    } else if raw.contains("登录已过期") || raw.contains("token") && lower.contains("expir") || lower.contains("401") {
        "登录已过期"
    } else if raw.contains("不是已登录") || raw.contains("未登录") || lower.contains("login") || lower.contains("auth") || lower.contains("unauth") {
        "未登录"
    } else if raw.contains("超时") || raw.contains("取消") || lower.contains("timeout") {
        "查询超时"
    } else if raw.contains("过期") || raw.contains("时间缺失") || lower.contains("expired") {
        "数据已过期"
    } else {
        "查询失败"
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderSnapshot {
    pub id: ProviderId,
    pub quota: Option<ProviderQuota>,
    pub error: Option<String>,
    pub refilled: bool,
    pub updated_at: u64,
}

impl ProviderSnapshot {
    pub fn empty(id: ProviderId) -> Self {
        Self { id, quota: None, error: None, refilled: false, updated_at: 0 }
    }

    pub fn apply_quota(&mut self, quota: ProviderQuota, now: u64) {
        let had_usage = self.quota.is_some_and(|old| old.five_pct < 100);
        if had_usage && quota.five_pct == 100 {
            self.refilled = true;
        } else if quota.five_pct < 100 {
            self.refilled = false;
        }
        self.quota = Some(quota);
        self.error = None;
        self.updated_at = now;
    }

    pub fn apply_error(&mut self, raw_err: &str, now: u64) {
        self.error = Some(plain_error_reason(raw_err).to_owned());
        self.quota = None;
        self.refilled = false;
        self.updated_at = now;
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuotaSnapshot {
    pub providers: [ProviderSnapshot; 3],
    pub updated_at: u64,
}

impl QuotaSnapshot {
    pub fn empty() -> Self {
        Self {
            providers: [
                ProviderSnapshot::empty(ProviderId::Codex),
                ProviderSnapshot::empty(ProviderId::Gemini),
                ProviderSnapshot::empty(ProviderId::Claude),
            ],
            updated_at: 0,
        }
    }

    pub fn is_stale(&self, now: u64) -> bool {
        self.updated_at == 0 || now.saturating_sub(self.updated_at) > STALE_SECS
    }

    pub fn freshness_label(&self, now: u64) -> String {
        if self.updated_at == 0 {
            return String::new();
        }
        let age = now.saturating_sub(self.updated_at);
        if age < 60 {
            "刚刚更新".into()
        } else if age < 3600 {
            format!("{}分钟前", age / 60)
        } else if age < 86400 {
            format!("{}小时前", age / 3600)
        } else {
            "待刷新".into()
        }
    }

    pub fn clear_refilled(&mut self) -> bool {
        let mut changed = false;
        for p in &mut self.providers {
            if p.refilled {
                p.refilled = false;
                changed = true;
            }
        }
        changed
    }

    pub fn next_reset_after(&self, now: u64) -> Option<u64> {
        let mut best: Option<u64> = None;
        for p in &self.providers {
            if let Some(q) = p.quota {
                for r in [q.five_reset, q.week_reset].into_iter().flatten() {
                    if r > now {
                        let due = r.saturating_add(5);
                        best = Some(best.map_or(due, |b| b.min(due)));
                    }
                }
            }
        }
        best
    }

    pub fn to_json(&self) -> String {
        let arr: Vec<Value> = self.providers.iter().map(|p| {
            let quota = p.quota.map(|q| json!({
                "five_pct": q.five_pct,
                "five_reset": q.five_reset,
                "week_pct": q.week_pct,
                "week_reset": q.week_reset,
            }));
            json!({
                "id": p.id.key(),
                "quota": quota,
                "error": p.error,
                "refilled": p.refilled,
                "updated_at": p.updated_at,
            })
        }).collect();
        json!({
            "updated_at": self.updated_at,
            "providers": arr,
        }).to_string()
    }

    pub fn from_json(raw: &str) -> Option<Self> {
        let v: Value = serde_json::from_str(raw).ok()?;
        let mut snap = Self::empty();
        snap.updated_at = v["updated_at"].as_u64().unwrap_or(0);
        let arr = v["providers"].as_array()?;
        for item in arr {
            let id = match item["id"].as_str()? {
                "codex" => ProviderId::Codex,
                "gemini" => ProviderId::Gemini,
                "claude" => ProviderId::Claude,
                _ => continue,
            };
            let slot = &mut snap.providers[id.index()];
            slot.updated_at = item["updated_at"].as_u64().unwrap_or(0);
            slot.refilled = item["refilled"].as_bool().unwrap_or(false);
            slot.error = item["error"].as_str().map(str::to_owned);
            if let Some(qv) = item["quota"].as_object() {
                let five_pct = qv.get("five_pct")?.as_u64()?.min(100) as u8;
                let week_pct = qv.get("week_pct")?.as_u64()?.min(100) as u8;
                let five_reset = qv.get("five_reset").and_then(Value::as_u64);
                let week_reset = qv.get("week_reset").and_then(Value::as_u64);
                slot.quota = Some(ProviderQuota { five_pct, five_reset, week_pct, week_reset });
            }
        }
        Some(snap)
    }

    pub fn load(root: &Path) -> Self {
        fs::read_to_string(root.join("quota-snapshot.json"))
            .ok()
            .and_then(|s| Self::from_json(&s))
            .unwrap_or_else(Self::empty)
    }

    pub fn save(&self, root: &Path) -> R<()> {
        atomic(&root.join("quota-snapshot.json"), &self.to_json())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouterLevel {
    Ok,
    Warn,
    Danger,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouterAdvice {
    pub level: RouterLevel,
    pub text: String,
}

/// 本地确定性单行算力路由建议器（零 LLM、零额外算力）
pub fn compute_smart_router(providers: &[ProviderSnapshot; 3], now: u64) -> RouterAdvice {
    let loaded = providers.iter().any(|p| p.quota.is_some() || p.error.is_some());
    if !loaded {
        return RouterAdvice { level: RouterLevel::Ok, text: "正在读取额度 · 稍候给出切换建议".into() };
    }

    let errored: Vec<&ProviderSnapshot> = providers.iter().filter(|p| p.error.is_some()).collect();
    let active: Vec<(&ProviderSnapshot, ProviderQuota, bool, bool, bool)> = providers.iter().filter_map(|p| {
        if p.error.is_some() {
            return None;
        }
        let q = p.quota?;
        let low = is_low_pool(&q);
        let fast = is_pace_fast(q.week_pct, week_time_left_pct(q.week_reset, now));
        let surplus = is_pace_surplus(p.id, &q, now);
        Some((p, q, low, fast, surplus))
    }).collect();

    let usable: Vec<_> = active.iter().filter(|(_, _, low, _, _)| !*low).copied().collect();
    let low_list: Vec<_> = active.iter().filter(|(_, _, low, _, _)| *low).copied().collect();
    let fast_list: Vec<_> = active.iter().filter(|(_, _, _, fast, _)| *fast).copied().collect();
    let surplus_list: Vec<_> = usable.iter().filter(|(_, _, _, _, surplus)| *surplus).copied().collect();

    if usable.is_empty() {
        return RouterAdvice { level: RouterLevel::Danger, text: "编码池均吃紧 · 建议切至独立权益池".into() };
    }
    if errored.len() >= 2 && usable.len() == 1 {
        return RouterAdvice {
            level: RouterLevel::Danger,
            text: format!("仅 {} 可用 · 其余请检查登录", usable[0].0.id.name()),
        };
    }

    let best = if !surplus_list.is_empty() {
        surplus_list
            .iter()
            .copied()
            .max_by_key(|(_, q, _, _, _)| (std::cmp::Reverse(q.week_reset.unwrap_or(u64::MAX)), q.week_pct, q.five_pct))
            .unwrap()
    } else {
        let normal_pace: Vec<_> = usable.iter().filter(|(_, _, _, fast, _)| !*fast).copied().collect();
        let candidates = if !normal_pace.is_empty() { &normal_pace } else { &usable };
        candidates
            .iter()
            .copied()
            .max_by_key(|(_, q, _, _, _)| (q.five_pct, q.week_pct))
            .unwrap()
    };

    if !low_list.is_empty() || !fast_list.is_empty() {
        let (warn_p, _, is_low, _, _) = if !low_list.is_empty() { low_list[0] } else { fast_list[0] };
        let reason = if is_low { "偏低" } else { "偏快" };
        if best.0.id != warn_p.id {
            return RouterAdvice {
                level: RouterLevel::Warn,
                text: format!("{} {} · 建议切 {} · 生图走权益", warn_p.id.name(), reason, best.0.id.name()),
            };
        }
        return RouterAdvice {
            level: RouterLevel::Warn,
            text: format!("{} {} · 非编码任务建议走独立权益池", warn_p.id.name(), reason),
        };
    }

    if errored.len() == 1 {
        return RouterAdvice {
            level: RouterLevel::Warn,
            text: format!("{} 异常 · 优先用 {}", errored[0].id.name(), best.0.id.name()),
        };
    }

    if !surplus_list.is_empty() {
        return RouterAdvice {
            level: RouterLevel::Ok,
            text: format!("{} 临近周重置 · 建议优先抓紧用", best.0.id.name()),
        };
    }

    let all_abundant = active.len() == 3
        && active.iter().all(|(_, q, low, fast, _)| !low && !fast && q.five_pct > 50 && q.week_pct > 50);
    if all_abundant {
        return RouterAdvice { level: RouterLevel::Ok, text: "三家额度充裕 · 优先用已预热池".into() };
    }

    RouterAdvice {
        level: RouterLevel::Ok,
        text: format!("推荐优先用 {} · 生图调研走权益", best.0.id.name()),
    }
}

/// 胶囊五态优先级：珊瑚红 > 琥珀黄 > 青蓝回血 > 翠绿 > 浅灰
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CapsuleState {
    TaskActive,
    Error,
    Low,
    Refilled,
    Connected,
    Off,
}

impl CapsuleState {
    pub fn color(self) -> u32 {
        match self {
            CapsuleState::Error => 0xff7c82,
            CapsuleState::TaskActive => 0x8b9cff,
            CapsuleState::Low => 0xf2b866,
            CapsuleState::Refilled => 0x65cce6,
            CapsuleState::Connected => 0x68dfa0,
            CapsuleState::Off => 0xadb6c5,
        }
    }
}

pub fn compute_capsule_state(
    providers: &[ProviderSnapshot; 3],
    warm_enabled: [bool; 3],
    refilled_ack: bool,
) -> CapsuleState {
    if (0..3).any(|i| warm_enabled[i] && providers[i].error.is_some()) {
        return CapsuleState::Error;
    }
    if providers.iter().any(|p| p.error.is_none() && p.quota.as_ref().is_some_and(is_low_pool)) {
        return CapsuleState::Low;
    }
    if !refilled_ack && providers.iter().any(|p| p.refilled) {
        return CapsuleState::Refilled;
    }
    if warm_enabled.iter().any(|&on| on) {
        return CapsuleState::Connected;
    }
    CapsuleState::Off
}

pub fn task_state(base: CapsuleState, failed: bool, active: bool, unread: bool) -> CapsuleState {
    if failed || base==CapsuleState::Error { CapsuleState::Error }
    else if active { CapsuleState::TaskActive }
    else if unread && base!=CapsuleState::Low { CapsuleState::Refilled }
    else { base }
}

/// 单池预热按钮小圆点颜色
pub fn provider_dot_color(p: &ProviderSnapshot, warm_on: bool) -> u32 {
    if !warm_on {
        return 0xadb6c5;
    }
    if p.error.is_some() {
        return 0xff7c82;
    }
    if p.quota.as_ref().is_some_and(is_low_pool) {
        return 0xf2b866;
    }
    if p.refilled {
        return 0x65cce6;
    }
    0x68dfa0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(id: ProviderId, five: u8, week: u8, week_reset: Option<u64>) -> ProviderSnapshot {
        ProviderSnapshot {
            id,
            quota: Some(ProviderQuota { five_pct: five, five_reset: Some(1_000_000 + 3600), week_pct: week, week_reset }),
            error: None,
            refilled: false,
            updated_at: 1_000_000,
        }
    }

    fn err_snap(id: ProviderId, msg: &str) -> ProviderSnapshot {
        ProviderSnapshot {
            id,
            quota: None,
            error: Some(plain_error_reason(msg).into()),
            refilled: false,
            updated_at: 1_000_000,
        }
    }

    #[test]
    fn remaining_pct_conversion_matches_official_cli() {
        assert_eq!(codex_remaining_pct(0.0), 100);
        assert_eq!(codex_remaining_pct(27.6), 72);
        assert_eq!(codex_remaining_pct(100.0), 0);
        assert_eq!(codex_remaining_pct(120.0), 0);
        assert_eq!(codex_remaining_pct(-5.0), 100);

        assert_eq!(agy_remaining_pct(0.7442078590393066), 74);
        assert_eq!(agy_remaining_pct(0.9890264272689819), 99);
        assert_eq!(agy_remaining_pct(0.9929548501968384), 99);
        assert_eq!(agy_remaining_pct(1.0), 100);
        assert_eq!(agy_remaining_pct(0.0), 0);
    }

    #[test]
    fn countdown_and_pacing_rules() {
        let now = 1_000_000;
        assert_eq!(format_five_countdown(100, None, now), "已满血");
        assert_eq!(format_five_countdown(100, Some(now), now), "已满血");
        assert_eq!(format_five_countdown(80, Some(now + 1800), now), "30m 后回满");
        assert_eq!(format_five_countdown(72, Some(now + 6120), now), "1h 42m 后回满");
        assert_eq!(format_five_countdown(50, Some(now + 7200), now), "2h 后回满");

        let half_week = Some(now + WEEK_SECS / 2);
        let left = week_time_left_pct(half_week, now).unwrap();
        assert!((left - 50.0).abs() < 0.01);
        assert!(is_pace_fast(35, Some(left)));
        assert!(!is_pace_fast(36, Some(left)));
    }

    #[test]
    fn plain_error_translation_covers_all_cases() {
        assert_eq!(plain_error_reason("未找到官方 Codex CLI"), "未安装 CLI");
        assert_eq!(plain_error_reason("登录已过期"), "登录已过期");
        assert_eq!(plain_error_reason("不是已登录的 Codex 额度"), "未登录");
        assert_eq!(plain_error_reason("AGY 查询或请求超时/取消"), "查询超时");
        assert_eq!(plain_error_reason("5 小时额度数据过期"), "数据已过期");
    }

    #[test]
    fn smart_router_handles_all_four_scenarios() {
        let now = 1_000_000;
        let wr = Some(now + (WEEK_SECS as f64 * 0.62) as u64);

        // 1. 三家充裕
        let abundant = [
            snap(ProviderId::Codex, 100, 84, wr),
            snap(ProviderId::Gemini, 88, 79, wr),
            snap(ProviderId::Claude, 76, 72, wr),
        ];
        let r1 = compute_smart_router(&abundant, now);
        assert_eq!(r1.level, RouterLevel::Ok);
        assert_eq!(r1.text, "三家额度充裕 · 优先用已预热池");

        // 2. 单家偏快
        let fast = [
            snap(ProviderId::Codex, 72, 38, wr),
            snap(ProviderId::Gemini, 88, 86, wr),
            snap(ProviderId::Claude, 60, 70, wr),
        ];
        let r2 = compute_smart_router(&fast, now);
        assert_eq!(r2.level, RouterLevel::Warn);
        assert_eq!(r2.text, "Codex 偏快 · 建议切 Gemini · 生图走权益");

        // 3. 多池异常仅剩单池可用
        let single = [
            snap(ProviderId::Codex, 70, 80, wr),
            err_snap(ProviderId::Gemini, "未登录"),
            err_snap(ProviderId::Claude, "未找到 Antigravity 官方 CLI"),
        ];
        let r3 = compute_smart_router(&single, now);
        assert_eq!(r3.level, RouterLevel::Danger);
        assert_eq!(r3.text, "仅 Codex 可用 · 其余请检查登录");

        // 4. 全池不可用或均告急
        let tight = [
            snap(ProviderId::Codex, 12, 14, wr),
            snap(ProviderId::Gemini, 10, 15, wr),
            snap(ProviderId::Claude, 8, 11, wr),
        ];
        let r4 = compute_smart_router(&tight, now);
        assert_eq!(r4.level, RouterLevel::Danger);
        assert_eq!(r4.text, "编码池均吃紧 · 建议切至独立权益池");
    }

    #[test]
    fn capsule_five_state_priority_and_ack() {
        let wr = Some(1_500_000);
        let ok = [
            snap(ProviderId::Codex, 80, 80, wr),
            snap(ProviderId::Gemini, 80, 80, wr),
            snap(ProviderId::Claude, 80, 80, wr),
        ];
        let mut refilled = ok.clone();
        refilled[1].refilled = true;
        let mut low = refilled.clone();
        low[0].quota.as_mut().unwrap().five_pct = 12;
        let mut err = low.clone();
        err[2] = err_snap(ProviderId::Claude, "登录已过期");

        assert_eq!(compute_capsule_state(&err, [true, true, true], false), CapsuleState::Error);
        assert_eq!(compute_capsule_state(&low, [true, true, true], false), CapsuleState::Low);
        assert_eq!(compute_capsule_state(&refilled, [true, true, true], false), CapsuleState::Refilled);
        assert_eq!(compute_capsule_state(&refilled, [true, true, true], true), CapsuleState::Connected);
        assert_eq!(compute_capsule_state(&ok, [false, false, false], true), CapsuleState::Off);
        // 未开预热的池报错不应把胶囊染红
        assert_eq!(compute_capsule_state(&err, [true, true, false], false), CapsuleState::Low);
    }

    #[test]
    fn refilled_detection_and_snapshot_roundtrip() {
        let mut slot = ProviderSnapshot::empty(ProviderId::Gemini);
        slot.apply_quota(ProviderQuota { five_pct: 60, five_reset: Some(1200), week_pct: 80, week_reset: Some(9000) }, 1000);
        assert!(!slot.refilled);
        slot.apply_quota(ProviderQuota { five_pct: 100, five_reset: None, week_pct: 80, week_reset: Some(9000) }, 1500);
        assert!(slot.refilled);

        let mut full = QuotaSnapshot::empty();
        full.providers[1] = slot;
        full.updated_at = 1500;
        let decoded = QuotaSnapshot::from_json(&full.to_json()).unwrap();
        assert_eq!(decoded, full);
        assert!(full.is_stale(1500 + 181));
        assert!(!full.is_stale(1500 + 180));
    }

    #[test]
    fn surplus_detection_uses_provider_ratios_and_is_mutually_exclusive_with_fast_or_low() {
        let now = 1_000_000;
        assert_eq!(ProviderId::Codex.week_to_five_ratio(), 5.5);
        assert_eq!(ProviderId::Gemini.week_to_five_ratio(), 4.0);
        assert_eq!(ProviderId::Claude.week_to_five_ratio(), 2.0);

        // 刚开新的一周（剩 6 天），满额不误报
        let fresh = ProviderQuota { five_pct: 100, five_reset: None, week_pct: 100, week_reset: Some(now + 6 * 86400) };
        for id in ProviderId::ALL {
            assert!(!is_pace_surplus(id, &fresh, now));
        }

        // 最后 1 小时、5h 满血、周剩 20%：Codex 需 1.1 窗 > 1.0 触发；Gemini(0.8) 与 Claude(0.4) 1 窗能花完不触发
        let last_hour = ProviderQuota { five_pct: 100, five_reset: None, week_pct: 20, week_reset: Some(now + 3600) };
        assert!(is_pace_surplus(ProviderId::Codex, &last_hour, now));
        assert!(!is_pace_surplus(ProviderId::Gemini, &last_hour, now));
        assert!(!is_pace_surplus(ProviderId::Claude, &last_hour, now));

        // 剩 20 小时、5h 满血、周剩 80%：Codex(4.4) 与 Gemini(3.2) > 3.1 触发；Claude(1.6) <= 3.1 不触发
        let twenty_hours = ProviderQuota { five_pct: 100, five_reset: None, week_pct: 80, week_reset: Some(now + 20 * 3600) };
        assert!(is_pace_surplus(ProviderId::Codex, &twenty_hours, now));
        assert!(is_pace_surplus(ProviderId::Gemini, &twenty_hours, now));
        assert!(!is_pace_surplus(ProviderId::Claude, &twenty_hours, now));

        // Claude 剩 12 小时、5h 满血、周剩 100%：needed=2.0 > usable=1.98 触发
        let claude_tight = ProviderQuota { five_pct: 100, five_reset: None, week_pct: 100, week_reset: Some(now + 12 * 3600) };
        assert!(is_pace_surplus(ProviderId::Claude, &claude_tight, now));

        // 低额度（<=15%）绝不触发抓紧用
        let low = ProviderQuota { five_pct: 10, five_reset: Some(now + 3600), week_pct: 15, week_reset: Some(now + 7200) };
        assert!(!is_pace_surplus(ProviderId::Codex, &low, now));
    }

    #[test]
    fn smart_router_prioritizes_surplus_pool_nearing_reset() {
        let now = 1_000_000;
        let far_reset = Some(now + 5 * 86400);
        let soon_reset = Some(now + 20 * 3600);

        // 即使三家额度都很充裕，Codex 临近周重置且抓紧用时优先推荐它
        let pools = [
            snap(ProviderId::Codex, 75, 80, soon_reset),
            snap(ProviderId::Gemini, 95, 95, far_reset),
            snap(ProviderId::Claude, 90, 90, far_reset),
        ];
        let advice = compute_smart_router(&pools, now);
        assert_eq!(advice.level, RouterLevel::Ok);
        assert_eq!(advice.text, "Codex 临近周重置 · 建议优先抓紧用");

        // Gemini 偏快时，优先建议切换到快过期的 Codex 而非剩更多的 Claude
        let fast_with_surplus = [
            snap(ProviderId::Codex, 70, 80, soon_reset),
            snap(ProviderId::Gemini, 60, 40, far_reset),
            snap(ProviderId::Claude, 95, 95, far_reset),
        ];
        let advice2 = compute_smart_router(&fast_with_surplus, now);
        assert_eq!(advice2.level, RouterLevel::Warn);
        assert_eq!(advice2.text, "Gemini 偏快 · 建议切 Codex · 生图走权益");
    }
}
