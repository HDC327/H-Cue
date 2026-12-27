use super::*;

#[test]
fn bank_roundtrip() {
    let src = "# AI 提示词库\n\n## 开始前\n\n### [p01] 对齐目标\n<!-- prompt -->\n第一行\n## 标题也保留\n<!-- /prompt -->\n\n## 进行时\n\n### [p02] 优化\n<!-- prompt -->\n提速100倍\n<!-- /prompt -->\n\n## 完成后\n";
    let bank = parse(src).unwrap();
    assert_eq!(bank.len(), 2);
    assert_eq!(bank[0].body, "第一行\n## 标题也保留");
    assert_eq!(bank[1].body, "提速100倍");
}

#[test]
fn rejects_invalid_prompt() {
    assert!(parse("## 开始前\n### [p01] 空\n<!-- prompt -->\n<!-- /prompt -->").is_err());
}

#[test]
fn delayed_hide() {
    assert!(!should_hide(349, false, false, false));
    assert!(should_hide(350, false, false, false));
    assert!(!should_hide(1000, true, false, false));
    assert!(!should_hide(1000, false, true, false));
    assert!(!should_hide(1000, false, false, true));
}

#[test]
fn stage_filter() {
    let src = "## 开始前\n### [p1] A\n<!-- prompt -->\nA\n<!-- /prompt -->\n## 进行时\n### [p2] B\n<!-- prompt -->\nB\n<!-- /prompt -->\n## 完成后\n### [p3] C\n<!-- prompt -->\nC\n<!-- /prompt -->\n";
    let p = parse(src).unwrap();
    assert_eq!(p.iter().filter(|p| p.stage == 1).count(), 1);
}

#[test]
fn flyout_centered_above_taskbar_and_clamped() {
    assert_eq!(flyout_position((1646, 1401, 1762, 1431), (0, 0, 2560, 1392), 436, 400), (1486, 982));
    assert_eq!(flyout_position((5, 1401, 121, 1431), (0, 0, 2560, 1392), 436, 400), (10, 982));
    assert_eq!(flyout_position((2450, 1401, 2560, 1431), (0, 0, 2560, 1392), 436, 400), (2114, 982));
}

#[test]
fn git_cache_retains_valid_content_on_invalid_response() {
    let dir = std::env::temp_dir().join(format!("promptbox-readonly-{}", unique_id()));
    fs::create_dir(&dir).unwrap();
    let first = "## 开始前\n### [p1] A\n<!-- prompt -->\n原文\n<!-- /prompt -->\n";
    let next = "## 完成后\n### [p2] B\n<!-- prompt -->\n新内容\n<!-- /prompt -->\n";
    let path = dir.join("PROMPTS.md");
    atomic(&path, first).unwrap();
    assert!(accept_remote(&dir, "bad").is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), first);
    assert_eq!(accept_remote(&dir, next).unwrap()[0].body, "新内容");
    assert_eq!(fs::read_to_string(&path).unwrap(), next);
    fs::remove_file(path).unwrap();
    fs::remove_dir(dir).unwrap();
}

#[test]
fn fullscreen_overlay_does_not_hide_capsule() {
    assert_eq!(cover_policy(true, true, true), CoverMode::TopmostOverlay);
    assert_eq!(cover_policy(true, true, false), CoverMode::Fullscreen);
    assert_eq!(cover_policy(false, true, true), CoverMode::Normal);
    assert_eq!(cover_policy(true, false, true), CoverMode::Normal);
}

#[test]
fn repository_config_is_readonly_and_validated() {
    assert_eq!(repo_endpoint("example/prompts").unwrap(), "repos/example/prompts/contents/PROMPTS.md?ref=main");
    assert!(repo_endpoint("example/prompts?token=secret").is_err());
    assert!(repo_endpoint("example/../prompts").is_err());
    assert!(repo_endpoint("https://example.com/prompts").is_err());
    assert!(repo_endpoint("example/prompts\nother/repo").is_err());
}

#[test]
fn purpose_tabs_support_new_and_legacy_headers() {
    assert_eq!(STAGES, ["需求", "优化", "验收"]);
    assert_eq!(TABS, ["需求", "优化", "验收", "额度", "权益"]);
    for headers in [["需求", "优化", "验收"], ["开始前", "进行时", "完成后"]] {
        let src = headers.iter().enumerate().map(|(i, h)| format!("## {h}\n### [p{i}] A\n<!-- prompt -->\n正文\n<!-- /prompt -->\n")).collect::<Vec<_>>().join("\n");
        let parsed = parse(&src).unwrap();
        assert_eq!(parsed.iter().map(|p| p.stage).collect::<Vec<_>>(), vec![0, 1, 2]);
    }
}

#[test]
fn builtin_benefits_and_protocol_allowlist() {
    assert_eq!(validate_benefit_url("https://flow.google").unwrap(), "https://flow.google");
    assert_eq!(validate_benefit_url("app://gemini").unwrap(), "app://gemini");
    assert!(validate_benefit_url("file:///C:/Windows/cmd.exe").is_err());
    assert!(validate_benefit_url("http://flow.google").is_err());
    assert!(validate_benefit_url("javascript:alert(1)").is_err());
    assert!(validate_benefit_url("app://other").is_err());
    assert!(validate_benefit_url(r"C:\Users\test\script.vbs").is_err());

    assert_eq!(BUILTIN_BENEFITS.len(), 6);
    for b in &BUILTIN_BENEFITS {
        assert!(validate_benefit_url(b.url).is_ok());
    }
    assert_eq!(BUILTIN_BENEFITS[1].title, "Gemini App");
    assert_eq!(BUILTIN_BENEFITS[1].url, "app://gemini");

    // 同步遇到含旧式「## 权益」章节的文档时平滑忽略，不报错
    let with_legacy = "## 需求\n### [p01] 测试\n<!-- prompt -->\n正文\n<!-- /prompt -->\n\n## 权益\n### [b01] Old\n<!-- benefit -->\nurl: https://flow.google\n<!-- /benefit -->\n";
    assert_eq!(parse(with_legacy).unwrap().len(), 1);
}

#[test]
fn real_prompts_file_parses_with_p09() {
    let raw = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("PROMPTS.md")).unwrap();
    let prompts = parse(&raw).unwrap();
    let p09 = prompts.iter().find(|p| p.id == "p09").unwrap();
    assert_eq!(p09.title, "你写生图词，我自己生图");
    assert!(p09.body.contains("生图清单"));
}

#[test]
fn shift_clipboard_composition() {
    assert_eq!(compose_clipboard(Some("error[E0382]"), "请分析", true), ("error[E0382]\n\n请分析".into(), true));
    assert_eq!(compose_clipboard(Some("   "), "请分析", true), ("请分析".into(), false));
    assert_eq!(compose_clipboard(None, "请分析", true), ("请分析".into(), false));
    assert_eq!(compose_clipboard(Some("请分析"), "请分析", true), ("请分析".into(), false));
    assert_eq!(compose_clipboard(Some("error[E0382]"), "请分析", false), ("请分析".into(), false));
}
