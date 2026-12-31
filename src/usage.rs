//! Lightweight local prompt click/copy usage counter (IDs and timestamps only; no clipboard text).
use crate::{atomic, R};
use serde_json::{json, Map, Value};
use std::{collections::BTreeMap, fs, path::Path};

pub const FILE_NAME: &str = "prompt-usage.json";
const DAY_SECS: u64 = 86_400;
const KEEP_DAYS: u64 = 90;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    pub total: u64,
    pub composed: u64,
    pub first_used_at: u64,
    pub last_used_at: u64,
    pub daily: BTreeMap<u64, u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PromptUsage {
    pub tracking_since: u64,
    pub updated_at: u64,
    pub items: BTreeMap<String, Entry>,
}

impl PromptUsage {
    pub fn record_in_memory(&mut self, id: &str, composed: bool, now: u64) {
        let key = id.trim();
        if key.is_empty() {
            return;
        }
        if self.tracking_since == 0 || (now > 0 && now < self.tracking_since) {
            self.tracking_since = now;
        }
        self.updated_at = self.updated_at.max(now);

        let entry = self.items.entry(key.to_owned()).or_default();
        entry.total = entry.total.saturating_add(1);
        if composed {
            entry.composed = entry.composed.saturating_add(1);
        }
        if entry.first_used_at == 0 || (now > 0 && now < entry.first_used_at) {
            entry.first_used_at = now;
        }
        entry.last_used_at = entry.last_used_at.max(now);

        let day = now / DAY_SECS;
        let count = entry.daily.entry(day).or_insert(0);
        *count = count.saturating_add(1);

        let cutoff = day.saturating_sub(KEEP_DAYS);
        for item in self.items.values_mut() {
            item.daily.retain(|&d, _| d >= cutoff);
        }
    }

    pub fn find_ci(&self, id: &str) -> Option<&Entry> {
        self.items.get(id).or_else(|| {
            self.items
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(id))
                .map(|(_, v)| v)
        })
    }

    pub fn to_json(&self) -> String {
        let mut items = Map::new();
        for (id, e) in &self.items {
            let mut daily = Map::new();
            for (day, count) in &e.daily {
                if *count > 0 {
                    daily.insert(day.to_string(), json!(count));
                }
            }
            items.insert(
                id.clone(),
                json!({
                    "total": e.total,
                    "composed": e.composed,
                    "first_used_at": e.first_used_at,
                    "last_used_at": e.last_used_at,
                    "daily": daily,
                }),
            );
        }
        json!({
            "version": 1,
            "tracking_since": self.tracking_since,
            "updated_at": self.updated_at,
            "items": items,
        })
        .to_string()
    }

    pub fn from_json(raw: &str) -> Option<Self> {
        let v: Value = serde_json::from_str(raw).ok()?;
        let items_obj = v.get("items")?.as_object()?;
        let mut out = Self {
            tracking_since: v.get("tracking_since").and_then(Value::as_u64).unwrap_or(0),
            updated_at: v.get("updated_at").and_then(Value::as_u64).unwrap_or(0),
            items: BTreeMap::new(),
        };
        for (id, item) in items_obj {
            let obj = item.as_object()?;
            let total = obj.get("total")?.as_u64()?;
            let composed = obj.get("composed").and_then(Value::as_u64).unwrap_or(0);
            let first_used_at = obj.get("first_used_at").and_then(Value::as_u64).unwrap_or(0);
            let last_used_at = obj.get("last_used_at").and_then(Value::as_u64).unwrap_or(0);
            let mut daily = BTreeMap::new();
            if let Some(dmap) = obj.get("daily").and_then(Value::as_object) {
                for (k, c) in dmap {
                    if let (Ok(day), Some(cnt)) = (k.parse::<u64>(), c.as_u64()) {
                        if cnt > 0 {
                            daily.insert(day, cnt);
                        }
                    }
                }
            }
            out.items.insert(
                id.clone(),
                Entry {
                    total,
                    composed,
                    first_used_at,
                    last_used_at,
                    daily,
                },
            );
        }
        Some(out)
    }
}

pub fn load_strict(root: &Path) -> R<Option<PromptUsage>> {
    let path = root.join(FILE_NAME);
    match fs::read_to_string(&path) {
        Ok(raw) => PromptUsage::from_json(&raw)
            .map(Some)
            .ok_or_else(|| "使用统计文件损坏".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err("使用统计文件读取失败".into()),
    }
}

pub fn record(root: &Path, id: &str, composed: bool, now: u64) -> R<()> {
    let mut usage = load_strict(root)?.unwrap_or_default();
    usage.record_in_memory(id, composed, now);
    atomic(&root.join(FILE_NAME), &usage.to_json())
}

pub fn window_uses(entry: &Entry, now: u64, days: u64) -> u64 {
    if days == 0 {
        return 0;
    }
    let today = now / DAY_SECS;
    entry
        .daily
        .iter()
        .filter(|(&day, _)| day <= today && today.saturating_sub(day) < days)
        .map(|(_, &c)| c)
        .sum()
}

pub fn summary_json(entry: Option<&Entry>, now: u64) -> Value {
    match entry {
        Some(e) => json!({
            "total": e.total,
            "composed": e.composed,
            "uses_7d": window_uses(e, now, 7),
            "uses_30d": window_uses(e, now, 30),
            "uses_90d": window_uses(e, now, 90),
            "first_used_at": if e.first_used_at > 0 { json!(e.first_used_at) } else { Value::Null },
            "last_used_at": if e.last_used_at > 0 { json!(e.last_used_at) } else { Value::Null },
        }),
        None => json!({
            "total": 0,
            "composed": 0,
            "uses_7d": 0,
            "uses_30d": 0,
            "uses_90d": 0,
            "first_used_at": Value::Null,
            "last_used_at": Value::Null,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::unique_id;

    #[test]
    fn record_aggregates_windows_and_prunes_old_days() {
        let mut u = PromptUsage::default();
        let d0 = 20_000 * DAY_SECS + 3600;
        u.record_in_memory("p01", false, d0);
        u.record_in_memory("p01", true, d0 + 100 * DAY_SECS);
        u.record_in_memory("p01", false, d0 + 106 * DAY_SECS);

        let e = u.find_ci("P01").unwrap();
        assert_eq!(e.total, 3);
        assert_eq!(e.composed, 1);
        assert_eq!(e.first_used_at, d0);
        assert_eq!(e.last_used_at, d0 + 106 * DAY_SECS);
        // 超过 90 天的日桶已被裁剪，但 total 保持历史累计
        assert!(!e.daily.contains_key(&20_000));
        let now = d0 + 106 * DAY_SECS;
        assert_eq!(window_uses(e, now, 7), 2);
        assert_eq!(window_uses(e, now, 30), 2);
        assert_eq!(window_uses(e, now, 90), 2);

        let roundtrip = PromptUsage::from_json(&u.to_json()).unwrap();
        assert_eq!(roundtrip, u);
    }

    #[test]
    fn record_persists_and_protects_corrupt_file() {
        let dir = std::env::temp_dir().join(format!("hcue-usage-{}", unique_id()));
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(load_strict(&dir).unwrap(), None);

        record(&dir, "p01", false, 1_700_000_000).unwrap();
        record(&dir, "p01", true, 1_700_000_100).unwrap();
        let loaded = load_strict(&dir).unwrap().unwrap();
        assert_eq!(loaded.items["p01"].total, 2);
        assert_eq!(loaded.items["p01"].composed, 1);

        // 文件损坏时报错且不覆盖坏文件
        fs::write(dir.join(FILE_NAME), "{broken").unwrap();
        assert!(load_strict(&dir).is_err());
        assert!(record(&dir, "p02", false, 1_700_000_200).is_err());
        assert_eq!(fs::read_to_string(dir.join(FILE_NAME)).unwrap(), "{broken");
        let _ = fs::remove_dir_all(dir);
    }
}
