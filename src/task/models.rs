//! Dynamic model and reasoning effort discovery for Codex and Antigravity pools.
//! Never hardcode task models here; hardcoded low-cost models belong exclusively to prewarm.
use super::*;
use std::io::Write;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffortOption {
    /// CLI argument value: Codex reasoning effort key (e.g. "high") or AGY full model ID (e.g. "gemini-4-neon-high").
    pub value: String,
    /// User-facing effort label (e.g. "High", "Medium", "默认").
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelOption {
    /// Stable model key: Codex model ID (e.g. "gpt-6.3-astra") or AGY base label (e.g. "Gemini Neon").
    pub id: String,
    pub label: String,
    pub efforts: Vec<EffortOption>,
    pub default_effort_idx: usize,
    pub is_default: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelPref {
    pub model: String,
    pub effort: String,
}

impl ModelPref {
    pub fn is_set(&self) -> bool {
        !self.model.is_empty()
    }
    pub fn json(&self) -> Value {
        json!({"model": self.model, "effort": self.effort})
    }
    pub fn parse(v: &Value) -> Self {
        Self {
            model: v["model"].as_str().unwrap_or_default().trim().to_string(),
            effort: v["effort"].as_str().unwrap_or_default().trim().to_string(),
        }
    }
}

impl ModelOption {
    pub fn resolve_selection(&self, effort_idx: usize) -> (String, String) {
        let e = self
            .efforts
            .get(effort_idx)
            .or_else(|| self.efforts.get(self.default_effort_idx))
            .or_else(|| self.efforts.first());
        match e {
            Some(opt) if opt.value.starts_with("gemini-") || opt.value.starts_with("claude-") => {
                (opt.value.clone(), if opt.label == "默认" { String::new() } else { opt.label.clone() })
            }
            Some(opt) => (self.id.clone(), opt.value.clone()),
            None => (self.id.clone(), String::new()),
        }
    }

    pub fn display_pair(&self, effort_idx: usize) -> String {
        let e = self
            .efforts
            .get(effort_idx)
            .or_else(|| self.efforts.get(self.default_effort_idx))
            .or_else(|| self.efforts.first());
        match e {
            Some(opt) if !opt.label.is_empty() && opt.label != "默认" => {
                format!("{} · {}", self.label, opt.label)
            }
            _ => self.label.clone(),
        }
    }
}

pub fn format_effort_label(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" => "默认".into(),
        "none" => "None".into(),
        "low" => "Low".into(),
        "medium" => "Medium".into(),
        "high" => "High".into(),
        "xhigh" => "XHigh".into(),
        "max" => "Max".into(),
        "ultra" => "Ultra".into(),
        "persistent" => "Persistent".into(),
        other => other.to_string(),
    }
}

fn effort_rank(label: &str) -> u8 {
    match label.to_ascii_lowercase().as_str() {
        "none" => 0,
        "low" => 1,
        "medium" => 2,
        "high" => 3,
        "xhigh" => 4,
        "max" => 5,
        "ultra" => 6,
        "persistent" => 7,
        _ => 9,
    }
}

fn parse_agy_effort_suffix(display: &str) -> Option<(&str, &str)> {
    let trimmed = display.trim();
    let open = trimmed.rfind(" (")?;
    if !trimmed.ends_with(')') {
        return None;
    }
    let effort = &trimmed[open + 2..trimmed.len() - 1];
    if matches!(
        effort.to_ascii_lowercase().as_str(),
        "none" | "low" | "medium" | "high" | "xhigh" | "max"
    ) {
        Some((trimmed[..open].trim(), effort))
    } else {
        None
    }
}

pub fn parse_codex_models(response: &Value) -> R<Vec<ModelOption>> {
    let arr = response["data"]
        .as_array()
        .ok_or("Codex 未返回可用模型列表")?;
    let mut out = Vec::new();
    for item in arr {
        if item["hidden"] == true {
            continue;
        }
        let Some(id) = item["model"]
            .as_str()
            .or_else(|| item["id"].as_str())
            .filter(|s| !s.trim().is_empty())
        else {
            continue;
        };
        let label = item["displayName"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(id)
            .to_string();
        let default_raw = item["defaultReasoningEffort"].as_str().unwrap_or("");
        let mut efforts = Vec::new();
        if let Some(list) = item["supportedReasoningEfforts"].as_array() {
            for e in list {
                let Some(val) = e["reasoningEffort"].as_str().filter(|s| !s.trim().is_empty())
                else {
                    continue;
                };
                efforts.push(EffortOption {
                    value: val.to_string(),
                    label: format_effort_label(val),
                });
            }
        }
        if efforts.is_empty() {
            efforts.push(EffortOption {
                value: String::new(),
                label: "默认".into(),
            });
        }
        let default_effort_idx = efforts
            .iter()
            .position(|e| e.value.eq_ignore_ascii_case(default_raw))
            .or_else(|| {
                efforts
                    .iter()
                    .position(|e| e.value.eq_ignore_ascii_case("medium"))
            })
            .unwrap_or(0);
        out.push(ModelOption {
            id: id.to_string(),
            label,
            efforts,
            default_effort_idx,
            is_default: item["isDefault"] == true,
        });
    }
    if out.is_empty() {
        return Err("未找到可用的 Codex 模型".into());
    }
    out.sort_by_key(|m| !m.is_default);
    Ok(out)
}

pub fn parse_agy_models(raw: &str, pool: usize) -> R<Vec<ModelOption>> {
    let prefix = match pool {
        1 => "gemini-",
        2 => "claude-",
        _ => return Err("额度池无效".into()),
    };
    let mut groups: Vec<ModelOption> = Vec::new();
    for line in raw.lines() {
        let Some((id_raw, name_raw)) = line.split_once('\t') else {
            continue;
        };
        let id = id_raw.trim();
        let display = name_raw.trim();
        if !id.starts_with(prefix) || display.is_empty() {
            continue;
        }
        let (base_label, effort_label) = match parse_agy_effort_suffix(display) {
            Some((base, eff)) => (base.to_string(), format_effort_label(eff)),
            None => (display.to_string(), "默认".to_string()),
        };
        let opt = EffortOption {
            value: id.to_string(),
            label: effort_label,
        };
        if let Some(existing) = groups.iter_mut().find(|g| g.label == base_label) {
            if !existing.efforts.iter().any(|e| e.value == opt.value) {
                existing.efforts.push(opt);
            }
        } else {
            groups.push(ModelOption {
                id: base_label.clone(),
                label: base_label,
                efforts: vec![opt],
                default_effort_idx: 0,
                is_default: groups.is_empty(),
            });
        }
    }
    for g in &mut groups {
        g.efforts.sort_by_key(|e| effort_rank(&e.label));
        g.default_effort_idx = g
            .efforts
            .iter()
            .position(|e| e.label.eq_ignore_ascii_case("high"))
            .or_else(|| {
                g.efforts
                    .iter()
                    .position(|e| e.label.eq_ignore_ascii_case("medium"))
            })
            .unwrap_or(0);
    }
    if groups.is_empty() {
        return Err("未找到当前池可用模型".into());
    }
    Ok(groups)
}

pub fn pick_initial(models: &[ModelOption], pref: &ModelPref) -> (usize, usize) {
    if !pref.model.is_empty() {
        // Direct match for AGY full model ID stored inside efforts[j].value
        for (mi, m) in models.iter().enumerate() {
            if let Some(ei) = m.efforts.iter().position(|e| e.value == pref.model) {
                return (mi, ei);
            }
        }
        // Direct match for Codex model ID + effort
        if let Some(mi) = models.iter().position(|m| m.id == pref.model) {
            let ei = models[mi]
                .efforts
                .iter()
                .position(|e| e.value.eq_ignore_ascii_case(&pref.effort))
                .unwrap_or(models[mi].default_effort_idx);
            return (mi, ei);
        }
    }
    let mi = models.iter().position(|m| m.is_default).unwrap_or(0);
    let ei = models
        .get(mi)
        .map(|m| m.default_effort_idx)
        .unwrap_or(0);
    (mi, ei)
}

pub fn format_task_model(model: &str, effort: &str) -> String {
    if model.is_empty() {
        return "客户端默认".into();
    }
    if effort.is_empty() {
        model.to_string()
    } else if model.to_ascii_lowercase().ends_with(&format!("-{}", effort.to_ascii_lowercase())) {
        model.to_string()
    } else {
        format!("{model} · {}", format_effort_label(effort))
    }
}

pub fn list(root: &Path, pool: usize, stop: &AtomicBool) -> R<Vec<ModelOption>> {
    if pool == 0 {
        let mut child =
            prewarm::spawn(&prewarm::executable()?, root, &["app-server", "--listen", "stdio://"])?;
        let rx = prewarm::lines(&mut child)?;
        let mut input = child.0.stdin.take().ok_or("模型接口不可用")?;
        if stop.load(Ordering::Acquire) {
            return Err("已取消".into());
        }
        writeln!(
            input,
            "{}",
            json!({"id":1,"method":"initialize","params":{"clientInfo":{"name":"hcue_models","version":"1.3"}}})
        )
        .map_err(|_| "连接中断")?;
        prewarm::reply(&rx, 1, stop).map_err(|_| "无法连接 Codex")?;
        writeln!(
            input,
            "{}\n{}",
            json!({"method":"initialized"}),
            json!({"id":2,"method":"model/list","params":{}})
        )
        .map_err(|_| "连接中断")?;
        let resp = prewarm::reply(&rx, 2, stop).map_err(|_| "无法读取 Codex 模型列表")?;
        return parse_codex_models(&resp);
    }
    let work = root.join("prewarm-agy-work");
    let _ = fs::create_dir_all(&work);
    let raw = agy::cli(&agy::executable()?, &work, &["models"], 25, stop, false)?;
    parse_agy_models(&raw, pool)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_codex_models_with_efforts_and_default_first() {
        let resp = json!({
            "data": [
                {"model": "gpt-6-luna", "displayName": "GPT-6-Luna", "hidden": false, "isDefault": false, "defaultReasoningEffort": "medium", "supportedReasoningEfforts": [{"reasoningEffort": "low"}, {"reasoningEffort": "medium"}]},
                {"model": "hidden-m", "displayName": "Hidden", "hidden": true, "isDefault": false, "defaultReasoningEffort": "low", "supportedReasoningEfforts": []},
                {"model": "gpt-6.3-astra", "displayName": "GPT-6.3-Astra", "hidden": false, "isDefault": true, "defaultReasoningEffort": "low", "supportedReasoningEfforts": [{"reasoningEffort": "low"}, {"reasoningEffort": "high"}, {"reasoningEffort": "xhigh"}]}
            ]
        });
        let list = parse_codex_models(&resp).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, "gpt-6.3-astra");
        assert_eq!(list[0].efforts.len(), 3);
        assert_eq!(list[0].default_effort_idx, 0);
        assert_eq!(
            pick_initial(&list, &ModelPref { model: "gpt-6.3-astra".into(), effort: "high".into() }),
            (0, 1)
        );
        assert_eq!(list[0].resolve_selection(2), ("gpt-6.3-astra".into(), "xhigh".into()));
    }

    #[test]
    fn parses_agy_models_grouped_by_pool_and_effort() {
        let raw = "\
Fetching available models...
gemini-4-neon-high\tGemini Neon (High)
gemini-4-neon-xhigh\tGemini Neon (XHigh)
gemini-4-neon-low\tGemini Neon (Low)
gemini-pro-orchestrator-neon\tOrchestrator (Neon)
claude-opus-5-5-low\tClaude Opus 5.5 (Low)
claude-opus-5-5-high\tClaude Opus 5.5 (High)
claude-sonnet-5-5-medium\tClaude Sonnet 5.5 (Medium)
";
        let g = parse_agy_models(raw, 1).unwrap();
        assert_eq!(g.len(), 2);
        assert_eq!(g[0].label, "Gemini Neon");
        let labels: Vec<_> = g[0].efforts.iter().map(|e| e.label.as_str()).collect();
        assert_eq!(labels, vec!["Low", "High", "XHigh"]);
        assert_eq!(g[0].default_effort_idx, 1); // High preferred
        assert_eq!(g[1].label, "Orchestrator (Neon)");
        assert_eq!(g[1].efforts[0].label, "默认");

        let c = parse_agy_models(raw, 2).unwrap();
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].label, "Claude Opus 5.5");
        assert_eq!(
            pick_initial(&c, &ModelPref { model: "claude-opus-5-5-low".into(), effort: "Low".into() }),
            (0, 0)
        );
        assert_eq!(
            c[0].resolve_selection(1),
            ("claude-opus-5-5-high".into(), "High".into())
        );
    }
}
