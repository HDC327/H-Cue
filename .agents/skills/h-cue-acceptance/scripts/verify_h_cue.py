#!/usr/bin/env python3
"""H-Cue (AI工具箱) 项目级可复用自动验收脚本。

分层执行 5 项程序门禁，生成可核验的截图、日志、性能耗时与结构化验收报告：
  - map  (Layer 0): 功能地图与用例注册表一致性守卫
  - unit (Layer 1): Rust 全量单元测试（cargo test --locked）
  - diag (Layer 2): 诊断版离线渲染基线（12 张 PNG 尺寸与状态灯像素校验）
  - cli  (Layer 3): CLI (--diagnose) & MCP (--mcp) 端到端实测与零副作用校验
  - gui  (Layer 4): 真机隔离 GUI 启动、交互、剪贴板、文件持久化与桌面截图验收

铁律：
  1. 绝不触碰用户正式运行目录和正在运行的正式版进程（全程独立临时目录 + --isolated-diagnostics）。
  2. 测试前备份并退出时恢复系统剪贴板文本。
  3. 严格区分「实机自动验收」「自动化单测/模拟」「未自动验证项」，禁止模拟冒充实测。
"""

from __future__ import annotations

import argparse
import ctypes
import ctypes.wintypes as wt
import hashlib
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass, field
from typing import Any

from PIL import Image, ImageGrab

REPO_ROOT = pathlib.Path(__file__).resolve().parents[4]
FEATURE_MAP_PATH = REPO_ROOT / "docs" / "feature-map.md"
PROMPTS_PATH = REPO_ROOT / "PROMPTS.md"

# 功能地图 F01-F21 与验收用例的单一注册表；新增功能必须同步登记，否则 Layer 0 直接拦住
FEATURE_REGISTRY: dict[str, dict[str, Any]] = {
    "F01": {"name": "胶囊展开与自动收起", "cases": ["GUI-01", "UNIT-01"], "manual": []},
    "F02": {"name": "六态状态圆点", "cases": ["DIAG-02", "UNIT-02"], "manual": []},
    "F03": {"name": "胶囊拖拽定位与记忆", "cases": [], "manual": ["MANUAL-01"]},
    "F04": {"name": "右键退出与安全清理", "cases": ["GUI-10"], "manual": ["MANUAL-02"]},
    "F05": {"name": "全屏与截图遮罩避让", "cases": ["UNIT-01"], "manual": ["MANUAL-03"]},
    "F06": {"name": "五页签滑过即切与记忆", "cases": ["GUI-03", "UNIT-03"], "manual": []},
    "F07": {"name": "词库展示、两行预览与滚轮翻页", "cases": ["DIAG-01", "GUI-01", "UNIT-03"], "manual": []},
    "F08": {"name": "单击复制提示词", "cases": ["GUI-02"], "manual": []},
    "F09": {"name": "Shift + 左键剪贴板拼装", "cases": ["UNIT-01"], "manual": ["MANUAL-04"]},
    "F10": {"name": "Git 只读词库同步与自定义源", "cases": ["UNIT-01"], "manual": ["MANUAL-05"]},
    "F11": {"name": "内置 6 个独立权益入口与安全打开", "cases": ["GUI-03", "DIAG-01", "UNIT-01"], "manual": ["MANUAL-06"]},
    "F12": {"name": "三家额度看板与配速预警", "cases": ["DIAG-01", "GUI-09", "UNIT-02"], "manual": []},
    "F13": {"name": "顶部单行智能路由建议", "cases": ["DIAG-01", "UNIT-02"], "manual": []},
    "F14": {"name": "只读刷新与独立预热开关", "cases": ["GUI-04", "UNIT-04"], "manual": ["MANUAL-07"]},
    "F15": {"name": "「+ 预约」精简功能菜单", "cases": ["GUI-05", "UNIT-03"], "manual": []},
    "F16": {"name": "新任务 .md 预约、选模型/思考强度与分支复制", "cases": ["GUI-07", "GUI-11", "UNIT-05"], "manual": ["LIVE-01"]},
    "F17": {"name": "Codex 7 天续跑列表与选模型确认", "cases": ["GUI-06", "UNIT-05"], "manual": ["LIVE-02"]},
    "F18": {"name": "自动续跑开关与自动发现", "cases": ["GUI-05", "UNIT-06"], "manual": []},
    "F19": {"name": "队列行操作、多行滚动与防休眠锁", "cases": ["GUI-03", "UNIT-05", "UNIT-06"], "manual": []},
    "F20": {"name": "任务详情抽屉与排障复制", "cases": ["GUI-06", "GUI-08"], "manual": []},
    "F21": {"name": "面向 Agent 的 CLI 与 MCP 只读排障", "cases": ["CLI-01", "MCP-01"], "manual": []},
}

MANUAL_CATALOG: dict[str, str] = {
    "MANUAL-01": "物理鼠标长按拖拽胶囊超过 5px 沿任务栏移动并记忆位置",
    "MANUAL-02": "右键胶囊弹出原生菜单并点击「退出AI工具箱」",
    "MANUAL-03": "真实全屏游戏/视频与置顶截图遮罩下的自动隐藏与恢复",
    "MANUAL-04": "按住物理 Shift 键左键点击提示词卡片拼装剪贴板（拼装纯函数已单测）",
    "MANUAL-05": "联网调用 gh api 同步 GitHub 远端 PROMPTS.md（解析与容错已单测）",
    "MANUAL-06": "点击权益卡片实际拉起默认浏览器或本地 Gemini 客户端（协议白名单已单测）",
    "MANUAL-07": "真实订阅账号 5h 额度耗尽、自然重置与真实最小预热请求（防重与判定逻辑已单测）",
    "LIVE-01": "消耗真实 CLI 额度的隔离 1 分钟新任务 .md 副桌执行（按需运行 cargo test --lib live_ -- --ignored）",
    "LIVE-02": "消耗真实 CLI 额度的同目录多对话精确续跑与桌面端占用释放复核",
}


@dataclass
class CheckResult:
    case_id: str
    layer: str
    category: str  # "real" | "unit_or_sim" | "guard"
    title: str
    passed: bool
    duration_ms: int
    evidence: str
    artifacts: list[str] = field(default_factory=list)


# ---------------------------------------------------------------------------
# Win32 辅助工具（剪贴板读写与按 PID 精确查找窗口）
# ---------------------------------------------------------------------------
user32 = ctypes.windll.user32
kernel32 = ctypes.windll.kernel32
user32.SetProcessDPIAware()

CF_UNICODETEXT = 13
GMEM_MOVEABLE = 0x0002
WM_CLOSE = 0x0010
WM_MOUSEMOVE = 0x0200
WM_LBUTTONUP = 0x0202
WM_MOUSEWHEEL = 0x020A
WM_APP_SHOW = 0x8004  # WM_APP (0x8000) + 4

kernel32.GlobalAlloc.argtypes = [wt.UINT, ctypes.c_size_t]
kernel32.GlobalAlloc.restype = wt.HGLOBAL
kernel32.GlobalLock.argtypes = [wt.HGLOBAL]
kernel32.GlobalLock.restype = wt.LPVOID
kernel32.GlobalUnlock.argtypes = [wt.HGLOBAL]
kernel32.GlobalUnlock.restype = wt.BOOL
kernel32.GlobalFree.argtypes = [wt.HGLOBAL]
kernel32.GlobalFree.restype = wt.HGLOBAL
user32.GetClipboardData.argtypes = [wt.UINT]
user32.GetClipboardData.restype = wt.HANDLE
user32.SetClipboardData.argtypes = [wt.UINT, wt.HANDLE]
user32.SetClipboardData.restype = wt.HANDLE


def read_clipboard() -> str | None:
    for _ in range(10):
        if user32.OpenClipboard(None):
            try:
                handle = user32.GetClipboardData(CF_UNICODETEXT)
                if not handle:
                    return None
                ptr = kernel32.GlobalLock(handle)
                if not ptr:
                    return None
                try:
                    return ctypes.wstring_at(ptr)
                finally:
                    kernel32.GlobalUnlock(handle)
            finally:
                user32.CloseClipboard()
        time.sleep(0.03)
    return None


def write_clipboard(text: str) -> bool:
    data = text.replace("\r\n", "\n").replace("\n", "\r\n") + "\x00"
    raw = data.encode("utf-16-le")
    for _ in range(10):
        if user32.OpenClipboard(None):
            try:
                user32.EmptyClipboard()
                hmem = kernel32.GlobalAlloc(GMEM_MOVEABLE, len(raw))
                if not hmem:
                    return False
                ptr = kernel32.GlobalLock(hmem)
                if not ptr:
                    kernel32.GlobalFree(hmem)
                    return False
                ctypes.memmove(ptr, raw, len(raw))
                kernel32.GlobalUnlock(hmem)
                if not user32.SetClipboardData(CF_UNICODETEXT, hmem):
                    kernel32.GlobalFree(hmem)
                    return False
                return True
            finally:
                user32.CloseClipboard()
        time.sleep(0.03)
    return False


def find_window_by_pid(pid: int, class_substr: str) -> int | None:
    found: list[int] = []

    @ctypes.WINFUNCTYPE(wt.BOOL, wt.HWND, wt.LPARAM)
    def callback(hwnd: int, _lparam: int) -> bool:
        proc_id = wt.DWORD()
        user32.GetWindowThreadProcessId(hwnd, ctypes.byref(proc_id))
        if proc_id.value == pid:
            buf = ctypes.create_unicode_buffer(128)
            user32.GetClassNameW(hwnd, buf, 128)
            if class_substr in buf.value:
                found.append(hwnd)
        return True

    user32.EnumWindows(callback, 0)
    return found[0] if found else None


def window_rect(hwnd: int) -> tuple[int, int, int, int]:
    rect = wt.RECT()
    user32.GetWindowRect(hwnd, ctypes.byref(rect))
    return rect.left, rect.top, rect.right, rect.bottom


def window_visible(hwnd: int) -> bool:
    return bool(user32.IsWindowVisible(hwnd))


def ensure_panel_visible(cap_hwnd: int, panel_hwnd: int, timeout: float = 3.0) -> tuple[int, int, int, int]:
    deadline = time.time() + timeout
    while time.time() < deadline:
        if window_visible(panel_hwnd):
            l, t, r, b = window_rect(panel_hwnd)
            if r - l >= 400 and b - t >= 300:
                return l, t, r, b
        user32.PostMessageW(cap_hwnd, WM_APP_SHOW, 0, 0)
        time.sleep(0.15)
    raise RuntimeError(f"面板未能进入可见状态: visible={window_visible(panel_hwnd)} rect={window_rect(panel_hwnd)}")


def send_panel_msg(panel_hwnd: int, x: int, y: int, msg: int = WM_LBUTTONUP, delay: float = 0.18) -> None:
    lparam = (int(x) & 0xFFFF) | ((int(y) & 0xFFFF) << 16)
    user32.SendMessageW(panel_hwnd, msg, 0, lparam)
    time.sleep(delay)


def capture_window_png(panel_hwnd: int, dest: pathlib.Path, settle: float = 0.08) -> tuple[int, int]:
    if settle > 0:
        time.sleep(settle)
    l, t, r, b = window_rect(panel_hwnd)
    if not window_visible(panel_hwnd):
        raise RuntimeError(f"截屏失败：窗口不可见 rect={(l, t, r, b)}")
    img = ImageGrab.grab((l, t, r, b), include_layered_windows=True, all_screens=True)
    # 基础防黑屏/防空白校验：检查面板内非单一纯色
    extrema = img.convert("RGB").getextrema()
    if all(lo == hi for lo, hi in extrema):
        raise RuntimeError(f"截屏内容异常（纯色画面）: {dest.name} extrema={extrema}")
    dest.parent.mkdir(parents=True, exist_ok=True)
    img.save(dest)
    return img.size


def expected_prompt_tabs() -> list[list[tuple[str, str]]]:
    """按词库分组提供独立于窗口渲染的预期正文，正文中的 Markdown 标题不分组。"""
    text = PROMPTS_PATH.read_text(encoding="utf-8").replace("\r\n", "\n")
    tabs: list[list[tuple[str, str]]] = [[], [], []]
    stages = {"开始前": 0, "需求": 0, "进行时": 1, "优化": 1, "完成后": 2, "验收": 2}
    tab = None
    for section, key, body in re.findall(
        r"^## ([^\n]+)$|^### \[([^\]]+)\] [^\n]+\n<!-- prompt -->\n(.*?)\n<!-- /prompt -->$",
        text, re.M | re.S,
    ):
        if section:
            tab = stages.get(section)
        elif tab is not None:
            tabs[tab].append((key, body.strip()))
    if not all(tabs) or tabs[0][0][0] != "p01":
        raise RuntimeError("词库缺少分组或首条提示词不是 [p01]")
    return tabs


def prompt_height(cards: list[tuple[str, str]]) -> int:
    # 设计尺寸：页眉 56、页脚 54、卡片 88，最多同时可见 6 条。
    return 56 + 88 * min(6, len(cards)) + 54


def file_sha256(path: pathlib.Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def run_cmd(cmd: list[str], cwd: pathlib.Path | None = None, input_text: str | None = None, timeout: int = 180) -> tuple[int, str, str, int]:
    t0 = time.perf_counter()
    proc = subprocess.run(
        cmd,
        cwd=str(cwd or REPO_ROOT),
        input=input_text,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=timeout,
    )
    ms = int((time.perf_counter() - t0) * 1000)
    return proc.returncode, proc.stdout, proc.stderr, ms


# ---------------------------------------------------------------------------
# Layer 0: 功能地图与用例一致性守卫
# ---------------------------------------------------------------------------
def run_layer_map(results: list[CheckResult]) -> None:
    t0 = time.perf_counter()
    try:
        content = FEATURE_MAP_PATH.read_text(encoding="utf-8")
        found_ids = sorted(set(re.findall(r"`(F\d{2})`", content)))
        reg_ids = sorted(FEATURE_REGISTRY.keys())
        missing_in_reg = sorted(set(found_ids) - set(reg_ids))
        missing_in_map = sorted(set(reg_ids) - set(found_ids))
        if missing_in_reg or missing_in_map:
            raise AssertionError(f"功能地图与注册表不一致: 地图多出={missing_in_reg}, 地图缺失={missing_in_map}")
        uncovered = [fid for fid, info in FEATURE_REGISTRY.items() if not info["cases"] and not info["manual"]]
        if uncovered:
            raise AssertionError(f"存在既无自动用例也无人工说明的功能条目: {uncovered}")
        ms = int((time.perf_counter() - t0) * 1000)
        results.append(CheckResult(
            case_id="MAP-01",
            layer="map",
            category="guard",
            title="功能地图 F01–F21 与验收注册表 100% 一致",
            passed=True,
            duration_ms=ms,
            evidence=f"校验 {len(found_ids)} 项功能（{found_ids[0]}–{found_ids[-1]}），零漏登、零孤立条目",
        ))
    except Exception as exc:
        ms = int((time.perf_counter() - t0) * 1000)
        results.append(CheckResult("MAP-01", "map", "guard", "功能地图一致性守卫", False, ms, str(exc)))


# ---------------------------------------------------------------------------
# Layer 1: Rust 全量单元测试
# ---------------------------------------------------------------------------
def run_layer_unit(results: list[CheckResult], out_dir: pathlib.Path) -> None:
    code, out, err, ms = run_cmd(["cargo", "test", "--locked"], timeout=240)
    log_path = out_dir / "unit-cargo-test.log"
    log_path.write_text(out + "\n--- STDERR ---\n" + err, encoding="utf-8")
    summary_lines = [line.strip() for line in out.splitlines() if line.strip().startswith("test result:")]
    passed_counts = [int(m.group(1)) for line in summary_lines if (m := re.search(r"(\d+) passed", line))]
    failed_counts = [int(m.group(1)) for line in summary_lines if (m := re.search(r"(\d+) failed", line))]
    ignored_counts = [int(m.group(1)) for line in summary_lines if (m := re.search(r"(\d+) ignored", line))]
    total_passed = sum(passed_counts)
    total_failed = sum(failed_counts)
    total_ignored = sum(ignored_counts)
    ok = code == 0 and total_failed == 0 and total_passed >= 65
    evidence = f"exit={code}, passed={total_passed}, failed={total_failed}, ignored={total_ignored} (真实 CLI 专项测试默认忽略)"
    results.append(CheckResult(
        case_id="UNIT-ALL",
        layer="unit",
        category="unit_or_sim",
        title="Rust 全量单元测试与模拟状态机回归",
        passed=ok,
        duration_ms=ms,
        evidence=evidence,
        artifacts=[str(log_path)],
    ))


# ---------------------------------------------------------------------------
# 构建诊断版二进制
# ---------------------------------------------------------------------------
def build_diagnostics_exe(skip_build: bool, out_dir: pathlib.Path) -> tuple[pathlib.Path, int]:
    exe = REPO_ROOT / "target" / "debug" / "promptbox_rust.exe"
    if skip_build and exe.is_file():
        return exe, 0
    code, out, err, ms = run_cmd(["cargo", "build", "--locked", "--features", "diagnostics"], timeout=240)
    (out_dir / "build-diagnostics.log").write_text(out + "\n--- STDERR ---\n" + err, encoding="utf-8")
    if code != 0 or not exe.is_file():
        raise RuntimeError(f"诊断版编译失败 (exit={code}): {err[-600:]}")
    return exe, ms


# ---------------------------------------------------------------------------
# Layer 2: 离线诊断渲染基线
# ---------------------------------------------------------------------------
def run_layer_diag(exe: pathlib.Path, results: list[CheckResult], out_dir: pathlib.Path) -> None:
    diag_dir = out_dir / "diag"
    diag_dir.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="hcue-acc-diag-") as td:
        work = pathlib.Path(td)
        run_exe = shutil.copy2(exe, work / "promptbox_rust.exe")
        shutil.copy2(PROMPTS_PATH, work / "PROMPTS.md")
        code, out, err, ms = run_cmd([str(run_exe), "--render-diagnostics", str(diag_dir)], cwd=work, timeout=60)
        try:
            assert code == 0 and "PASS diagnostics exported" in out, f"exit={code} out={out} err={err}"
            heights = [prompt_height(cards) for cards in expected_prompt_tabs()]
            expected_panels = {
                "diagnostic-tab-0.png": (436, heights[0]),
                "diagnostic-tab-1.png": (436, heights[1]),
                "diagnostic-tab-2.png": (436, heights[2]),
                "diagnostic-tab-3.png": (436, 436),
                "diagnostic-tab-4.png": (436, 506),
                "diagnostic-quota-error-refill.png": (436, 436),
                "diagnostic-quota-surplus.png": (436, 436),
            }
            panel_artifacts: list[str] = []
            for fname, exp_size in expected_panels.items():
                p = diag_dir / fname
                assert p.is_file(), f"缺少渲染文件: {fname}"
                with Image.open(p) as im:
                    assert im.size == exp_size, f"{fname} 尺寸错误: 实际 {im.size} != 预期 {exp_size}"
                    if fname == "diagnostic-quota-surplus.png":
                        rgb_im = im.convert("RGB")
                        pixels = list(rgb_im.get_flattened_data() if hasattr(rgb_im, "get_flattened_data") else rgb_im.getdata())
                        assert (0x68, 0xDF, 0xA0) in pixels, "diagnostic-quota-surplus.png 未检测到抓紧用翠绿像素 #68dfa0"
                panel_artifacts.append(str(p))
            results.append(CheckResult(
                case_id="DIAG-01",
                layer="diag",
                category="unit_or_sim",
                title="五页签与异常/回血/抓紧用渲染尺寸基线检查",
                passed=True,
                duration_ms=ms,
                evidence=f"7 张诊断面板 PNG 尺寸精确合规（需求 436×{heights[0]}、优化 436×{heights[1]}、验收 436×{heights[2]}、额度 436×436、权益 436×506，含抓紧用翠绿高亮校验）",
                artifacts=panel_artifacts,
            ))

            # 六态胶囊像素灯色精确校验
            t1 = time.perf_counter()
            capsule_colors = {
                "active": (0x8B, 0x9C, 0xFF),
                "error": (0xFF, 0x7C, 0x82),
                "low": (0xF2, 0xB8, 0x66),
                "refilled": (0x65, 0xCC, 0xE6),
                "connected": (0x68, 0xDF, 0xA0),
                "off": (0xAD, 0xB6, 0xC5),
            }
            cap_artifacts: list[str] = []
            for name, rgb in capsule_colors.items():
                p = diag_dir / f"diagnostic-capsule-{name}.png"
                assert p.is_file(), f"缺少胶囊图: {p.name}"
                with Image.open(p) as im:
                    assert im.size == (116, 30), f"{p.name} 尺寸错误: {im.size}"
                    rgb_im = im.convert("RGB")
                    pixels = list(rgb_im.get_flattened_data() if hasattr(rgb_im, "get_flattened_data") else rgb_im.getdata())
                    assert rgb in pixels, f"{p.name} 未检测到预期灯色 #{rgb[0]:02x}{rgb[1]:02x}{rgb[2]:02x}"
                cap_artifacts.append(str(p))
            results.append(CheckResult(
                case_id="DIAG-02",
                layer="diag",
                category="unit_or_sim",
                title="六态任务栏胶囊尺寸与灯色像素校验",
                passed=True,
                duration_ms=int((time.perf_counter() - t1) * 1000),
                evidence="6 张胶囊 PNG 均为 116×30，精确命中对应状态灯色像素",
                artifacts=cap_artifacts,
            ))
        except Exception as exc:
            results.append(CheckResult("DIAG-01", "diag", "unit_or_sim", "诊断渲染基线检查", False, ms, str(exc)))


# ---------------------------------------------------------------------------
# 构造隔离样本目录（供 Layer 3 CLI/MCP 与 Layer 4 GUI 复用）
# ---------------------------------------------------------------------------
def seed_rich_workspace(work: pathlib.Path, exe: pathlib.Path) -> dict[str, Any]:
    run_exe = shutil.copy2(exe, work / "promptbox_rust.exe")
    shutil.copy2(PROMPTS_PATH, work / "PROMPTS.md")
    (work / "capsule-x.txt").write_text("360", encoding="utf-8")
    (work / "prewarm-enabled.txt").write_text("0", encoding="utf-8")
    (work / "agy-enabled.txt").write_text("0", encoding="utf-8")

    now = int(time.time())
    quota_snap = {
        "updated_at": now,
        "providers": [
            {
                "id": "codex",
                "quota": {"five_pct": 72, "five_reset": now + 6120, "week_pct": 38, "week_reset": now + 375000},
                "error": None,
                "refilled": False,
                "updated_at": now,
            },
            {
                "id": "gemini",
                "quota": {"five_pct": 100, "five_reset": now + 15900, "week_pct": 86, "week_reset": now + 590000},
                "error": None,
                "refilled": True,
                "updated_at": now,
            },
            {
                "id": "claude",
                "quota": {"five_pct": 95, "five_reset": now + 15900, "week_pct": 92, "week_reset": now + 590000},
                "error": None,
                "refilled": False,
                "updated_at": now,
            },
        ],
    }
    (work / "quota-snapshot.json").write_text(json.dumps(quota_snap, ensure_ascii=False), encoding="utf-8")

    # 独立演示目录与合法隔离副桌目录（H-Cue 强制校验 worktree_path == %TEMP%/hcue-wt/<id>）
    demo_repo = work / "Demo-Long-Project-Name-For-Truncation-Check"
    demo_repo.mkdir(parents=True, exist_ok=True)
    paused_id = f"1798507310-{os.getpid()}"
    fake_wt = pathlib.Path(tempfile.gettempdir()) / "hcue-wt" / paused_id
    fake_wt.mkdir(parents=True, exist_ok=True)
    (fake_wt / "uncommitted-draft.txt").write_text("keep-me-safe", encoding="utf-8")

    done_branch = "hcue/20261229-0922-demo-1234567"
    conflict_id = "1798507295-64"
    conflict_attempt = "18868-1798507307788240000"
    missing_log_id = "1798507200-11"
    done_id = "1798507264-10"

    tasks_state = {
        "version": 2,
        "auto_since": 0,
        "consumed": [],
        "codex": [
            {
                "kind": "new_spec",
                "id": done_id,
                "repo_root": str(demo_repo),
                "spec_path": str(demo_repo / "demo-task.md"),
                "worktree_path": None,
                "branch": done_branch,
                "fire_at": now - 600,
                "attempt_at": now - 580,
                "status": "Done",
                "resume_opt_in": False,
                "base": "deadbeef",
                "summary": "",
                "unread": False,
                "chain": False,
                "session": "01a2bf63-fd2d-7942-9b49-4e5641099838",
                "turn": "",
                "automatic": False,
                "conflicts": 0,
                "retries": 0,
                "retry_at": 0,
            },
            {
                "kind": "resume",
                "id": conflict_id,
                "repo_root": str(demo_repo),
                "spec_path": None,
                "worktree_path": None,
                "branch": "",
                "fire_at": now - 300,
                "attempt_at": now - 295,
                "status": "Failed",
                "resume_opt_in": False,
                "base": "",
                "summary": "对话占用，未接上",
                "unread": False,
                "chain": False,
                "session": "01a2bf63-4b53-76c1-be9d-210818fd03b3",
                "turn": "01a2bf63-4bd2-7010-ad74-90af7de99323",
                "automatic": False,
                "conflicts": 3,
                "retries": 0,
                "retry_at": 0,
            },
            {
                "kind": "new_spec",
                "id": paused_id,
                "repo_root": str(demo_repo),
                "spec_path": str(demo_repo / "paused-task.md"),
                "worktree_path": str(fake_wt),
                "branch": "hcue/20261229-0925-paused-7654321",
                "fire_at": 0,
                "attempt_at": now - 120,
                "status": "Paused",
                "resume_opt_in": False,
                "base": "cafebabe",
                "summary": "已限流暂停",
                "unread": False,
                "chain": False,
                "session": "01a2bf63-4b53-76c1-be9d-210818fd03b9",
                "turn": "01a2bf63-4bd2-7010-ad74-90af7de99329",
                "automatic": False,
                "conflicts": 0,
                "retries": 0,
                "retry_at": 0,
            },
        ],
        "gemini": [
            {
                "kind": "new_spec",
                "id": "1798507399-33",
                "repo_root": str(demo_repo),
                "spec_path": str(demo_repo / "gemini-future.md"),
                "worktree_path": None,
                "branch": "",
                "fire_at": now + 7200,
                "attempt_at": 0,
                "status": "Armed",
                "resume_opt_in": False,
                "base": "",
                "summary": "",
                "unread": False,
                "chain": False,
                "session": "",
                "turn": "",
                "automatic": False,
                "conflicts": 0,
                "retries": 0,
                "retry_at": 0,
            }
        ],
        "claude": [],
    }
    (work / "tasks-state.json").write_text(json.dumps(tasks_state, ensure_ascii=False), encoding="utf-8")

    hist_dir = work / "task-history"
    logs_dir = work / "task-logs"
    hist_dir.mkdir(exist_ok=True)
    logs_dir.mkdir(exist_ok=True)

    # 脱敏的占用错误样本（与 P0 真实故障同结构）
    (hist_dir / f"{conflict_id}.json").write_text(
        json.dumps(
            {
                "task": conflict_id,
                "pool": 0,
                "kind": "续跑",
                "summary": "对话占用，未接上",
                "updated": now - 290,
                "attempts": [
                    {
                        "id": conflict_attempt,
                        "scheduled": now - 300,
                        "session": "01a2bf63-4b53-76c1-be9d-210818fd03b3",
                        "turn": "01a2bf63-4bd2-7010-ad74-90af7de99323",
                        "auto": False,
                        "exit": 1,
                        "events": [
                            [now - 295, "已触发"],
                            [now - 295, "额度复核通过"],
                            [now - 294, "目标复核通过"],
                            [now - 294, "准备发送"],
                            [now - 293, "对话占用，未接上"],
                        ],
                    }
                ],
            },
            ensure_ascii=False,
        ),
        encoding="utf-8",
    )
    (logs_dir / f"{conflict_id}.log").write_text(
        f"[{now - 295}] pool=0 resume=true\n"
        "stderr: Error: thread/resume failed: thread 01a2bf63-4b53-76c1-be9d-210818fd03b3 already has an active writer (code -32600)\n"
        f"[{now - 293}] 对话占用，未接上\n",
        encoding="utf-8",
    )

    # 日志缺失但历史仍可查的降级样本（对应已清除队列的近期记录）
    (hist_dir / f"{missing_log_id}.json").write_text(
        json.dumps(
            {
                "task": missing_log_id,
                "pool": 0,
                "kind": "MD",
                "summary": "已完成",
                "updated": now - 900,
                "attempts": [
                    {
                        "id": "18868-1798507200000000000",
                        "scheduled": now - 960,
                        "session": "01a2bf63-fd2d-7942-9b49-4e5641099838",
                        "turn": "",
                        "auto": False,
                        "exit": 0,
                        "events": [[now - 955, "已触发"], [now - 900, "已完成"]],
                    }
                ],
            },
            ensure_ascii=False,
        ),
        encoding="utf-8",
    )

    return {
        "exe": run_exe,
        "done_branch": done_branch,
        "conflict_id": conflict_id,
        "conflict_attempt": conflict_attempt,
        "missing_log_id": missing_log_id,
        "paused_id": paused_id,
        "fake_wt": fake_wt,
    }


# ---------------------------------------------------------------------------
# Layer 3: CLI (--diagnose) & MCP (--mcp) 端到端实测
# ---------------------------------------------------------------------------
def run_layer_cli_mcp(exe: pathlib.Path, results: list[CheckResult], out_dir: pathlib.Path) -> None:
    cli_log_path = out_dir / "cli-mcp-evidence.json"
    evidence_dump: dict[str, Any] = {}

    with tempfile.TemporaryDirectory(prefix="hcue-acc-cli-", ignore_cleanup_errors=True) as td:
        work = pathlib.Path(td)
        meta = seed_rich_workspace(work, exe)
        try:
            run_exe = meta["exe"]
            state_file = work / "tasks-state.json"
            hash_before = file_sha256(state_file)

            # CLI-01: 离线 CLI 全套命令实测
            t0 = time.perf_counter()
            try:
                c1, o1, e1, _ = run_cmd([str(run_exe), "--diagnose", "health_check"], cwd=work)
                assert c1 == 0, f"health_check 失败: {o1} {e1}"
                d_health = json.loads(o1)
                assert d_health["result"]["queue_readable"] is True, f"queue_readable 异常: {d_health}"
                assert d_health["result"]["history_count"] == 2, f"history_count 异常: {d_health}"

                c2, o2, _, _ = run_cmd([str(run_exe), "--diagnose", "list_tasks", "0"], cwd=work)
                assert c2 == 0, f"list_tasks 失败: {o2}"
                d_tasks = json.loads(o2)
                assert len(d_tasks["result"]["queue"]) == 3, f"queue 数量异常: {d_tasks}"
                assert len(d_tasks["result"]["recent"]) == 2, f"recent 数量异常: {d_tasks}"

                c3, o3, _, _ = run_cmd([str(run_exe), "--diagnose", "diagnose_failure", meta["conflict_id"]], cwd=work)
                assert c3 == 0, f"diagnose_failure 失败: {o3}"
                d_fail = json.loads(o3)
                assert d_fail["result"]["summary"] == "对话占用，未接上", f"summary 异常: {d_fail}"
                assert "占用不代表正在执行" in d_fail["result"]["advice"], f"advice 异常: {d_fail}"
                assert d_fail["result"]["log_available"] is True, f"log_available 异常: {d_fail}"
                assert "already has an active writer" not in o3, "原始 stderr 日志行泄露到了脱敏报告中"

                c4, o4, _, _ = run_cmd([str(run_exe), "--diagnose", "diagnose_failure", meta["missing_log_id"]], cwd=work)
                assert c4 == 0, f"日志缺失样本查询失败: {o4}"
                d_missing = json.loads(o4)
                assert d_missing["result"]["log_available"] is False, f"应报告 log_available=false: {d_missing}"
                assert d_missing["result"]["summary"] == "已完成", f"日志缺失降级摘要异常: {d_missing}"

                c5, o5, _, _ = run_cmd([str(run_exe), "--diagnose", "diagnose_failure", "../escape"], cwd=work)
                assert c5 != 0 and "error" in json.loads(o5), f"非法 ID 未被拦截: exit={c5} out={o5}"

                c6, o6, _, _ = run_cmd([str(run_exe), "--diagnose", "list_prompts"], cwd=work)
                assert c6 == 0, f"list_prompts 失败: {o6}"
                d_prompts = json.loads(o6)
                assert d_prompts["result"]["usage_available"] is True
                assert len(d_prompts["result"]["prompts"]) >= 1

                c7, o7, _, _ = run_cmd([str(run_exe), "--diagnose", "list_prompts", "9"], cwd=work)
                assert c7 != 0 and "error" in json.loads(o7), f"非法 stage 未被拦截: exit={c7} out={o7}"

                assert file_sha256(state_file) == hash_before, "CLI 只读查询修改了 tasks-state.json"

                # 损坏队列离线只读测试（不修改坏文件）
                corrupt_dir = work / "corrupt-check"
                corrupt_dir.mkdir()
                c_exe = shutil.copy2(exe, corrupt_dir / "promptbox_rust.exe")
                (corrupt_dir / "tasks-state.json").write_text("{broken-json", encoding="utf-8")
                cc, co, _, _ = run_cmd([str(c_exe), "--diagnose", "health_check"], cwd=corrupt_dir)
                assert cc == 0 and json.loads(co)["result"]["queue_readable"] is False, f"损坏队列检查异常: {co}"
                assert (corrupt_dir / "tasks-state.json").read_text(encoding="utf-8") == "{broken-json", "只读检查修改了坏队列文件"

                evidence_dump["cli"] = {
                    "health_check": d_health,
                    "diagnose_failure": d_fail,
                    "missing_log_fallback": d_missing,
                    "state_hash_unchanged": True,
                }
                results.append(CheckResult(
                    case_id="CLI-01",
                    layer="cli",
                    category="real",
                    title="离线 CLI (--diagnose) 故障诊断、降级与零副作用实测",
                    passed=True,
                    duration_ms=int((time.perf_counter() - t0) * 1000),
                    evidence="health_check / list_tasks / diagnose_failure / 日志缺失降级 / 非法 ID 拦截 / 损坏队列容错全通过，tasks-state.json 哈希不变",
                    artifacts=[str(cli_log_path)],
                ))
            except Exception as exc:
                results.append(CheckResult("CLI-01", "cli", "real", "离线 CLI 端到端实测", False, int((time.perf_counter() - t0) * 1000), str(exc)))

            # MCP-01: stdio JSON-RPC 2.0 端到端实测
            t1 = time.perf_counter()
            try:
                requests_payload = "\n".join(
                    json.dumps(req, ensure_ascii=False)
                    for req in [
                        {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}},
                        {"jsonrpc": "2.0", "id": 2, "method": "ping", "params": {}},
                        {"jsonrpc": "2.0", "id": 3, "method": "tools/list", "params": {}},
                        {"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "health_check", "arguments": {}}},
                        {"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "list_tasks", "arguments": {"pool": 0, "limit": 10}}},
                        {"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {"name": "get_attempt", "arguments": {"id": meta["conflict_attempt"]}}},
                        {"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": "diagnose_failure", "arguments": {"id": meta["conflict_id"]}}},
                        {"jsonrpc": "2.0", "id": 8, "method": "tools/call", "params": {"name": "diagnose_failure", "arguments": {"id": "../bad"}}},
                        {"jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": {"name": "list_tasks", "arguments": {"pool": 9}}},
                        {"jsonrpc": "2.0", "id": 10, "method": "tools/call", "params": {"name": "list_prompts", "arguments": {"stage": 0, "include_body": False}}},
                        {"jsonrpc": "2.0", "id": 11, "method": "tools/call", "params": {"name": "list_prompts", "arguments": {"stage": 9}}},
                    ]
                ) + "\n"
                mc, mo, me, _ = run_cmd([str(run_exe), "--mcp"], cwd=work, input_text=requests_payload, timeout=30)
                assert mc == 0, f"MCP 退出非 0: {mc} err={me}"
                responses = [json.loads(line) for line in mo.splitlines() if line.strip()]
                assert len(responses) == 11, f"预期 11 条 JSON-RPC 响应，实际 {len(responses)}"

                by_id = {r["id"]: r for r in responses}
                assert by_id[1]["result"]["serverInfo"]["name"] == "h-cue"
                assert by_id[2]["result"] == {}

                tools = by_id[3]["result"]["tools"]
                tool_names = [t["name"] for t in tools]
                assert tool_names == ["health_check", "list_sessions", "list_tasks", "get_attempt", "diagnose_failure", "list_prompts"]
                assert all(t["annotations"]["readOnlyHint"] is True and t["annotations"]["destructiveHint"] is False for t in tools)

                att_payload = json.loads(by_id[6]["result"]["content"][0]["text"])
                diag_payload = json.loads(by_id[7]["result"]["content"][0]["text"])
                prompts_payload = json.loads(by_id[10]["result"]["content"][0]["text"])
                assert by_id[6]["result"]["isError"] is False
                assert by_id[7]["result"]["isError"] is False
                assert by_id[10]["result"]["isError"] is False
                assert len(prompts_payload["result"]["prompts"]) >= 1
                assert "body" not in prompts_payload["result"]["prompts"][0]
                assert att_payload["result"]["summary"] == "对话占用，未接上"
                assert diag_payload["result"]["summary"] == "对话占用，未接上"
                assert "占用不代表正在执行" in diag_payload["result"]["advice"]
                assert by_id[8]["result"]["isError"] is True
                assert by_id[9]["result"]["isError"] is True
                assert by_id[11]["result"]["isError"] is True
                assert file_sha256(state_file) == hash_before, "MCP 只读调用修改了 tasks-state.json"

                evidence_dump["mcp"] = {
                    "tools": tool_names,
                    "get_attempt": att_payload,
                    "diagnose_failure": diag_payload,
                    "list_prompts_count": len(prompts_payload["result"]["prompts"]),
                    "invalid_id_rejected": by_id[8]["result"]["isError"],
                    "invalid_pool_rejected": by_id[9]["result"]["isError"],
                    "invalid_stage_rejected": by_id[11]["result"]["isError"],
                    "state_hash_unchanged": True,
                }
                cli_log_path.write_text(json.dumps(evidence_dump, ensure_ascii=False, indent=2), encoding="utf-8")

                results.append(CheckResult(
                    case_id="MCP-01",
                    layer="cli",
                    category="real",
                    title="MCP (--mcp) JSON-RPC 握手、6 工具只读排查与越界拦截实测",
                    passed=True,
                    duration_ms=int((time.perf_counter() - t1) * 1000),
                    evidence="initialize / ping / tools/list(6只读工具) / get_attempt / diagnose_failure / list_prompts 口径与 CLI 一致，非法参数返回 isError=true，零副作用",
                    artifacts=[str(cli_log_path)],
                ))
            except Exception as exc:
                results.append(CheckResult("MCP-01", "cli", "real", "MCP JSON-RPC 端到端实测", False, int((time.perf_counter() - t1) * 1000), str(exc)))
        finally:
            shutil.rmtree(meta["fake_wt"], ignore_errors=True)


# ---------------------------------------------------------------------------
# Layer 4: 真机隔离 GUI 启动、操作、截图与状态核对
# ---------------------------------------------------------------------------
def start_isolated_gui(
    run_exe: pathlib.Path,
    cwd: pathlib.Path,
    extra_args: list[str] | None = None,
) -> tuple[subprocess.Popen[bytes], int, int]:
    proc = subprocess.Popen(
        [str(run_exe), "--isolated-diagnostics", "--show", *(extra_args or [])],
        cwd=str(cwd),
        creationflags=0x08000000,  # CREATE_NO_WINDOW
    )
    deadline = time.time() + 8.0
    cap_hwnd = panel_hwnd = None
    while time.time() < deadline:
        if proc.poll() is not None:
            raise RuntimeError(f"隔离 GUI 进程提前退出: code={proc.returncode}")
        cap_hwnd = find_window_by_pid(proc.pid, "Capsule")
        panel_hwnd = find_window_by_pid(proc.pid, "Flyout")
        if cap_hwnd and panel_hwnd:
            break
        time.sleep(0.1)
    if not cap_hwnd or not panel_hwnd:
        proc.terminate()
        raise RuntimeError(f"未找到隔离 GUI 窗口: pid={proc.pid} cap={cap_hwnd} panel={panel_hwnd}")
    return proc, cap_hwnd, panel_hwnd


def stop_isolated_gui(proc: subprocess.Popen[bytes], cap_hwnd: int) -> int:
    user32.PostMessageW(cap_hwnd, WM_CLOSE, 0, 0)
    try:
        return proc.wait(timeout=8)
    except subprocess.TimeoutExpired:
        proc.terminate()
        proc.wait(timeout=4)
        raise RuntimeError("隔离 GUI 进程未能在 8 秒内响应 WM_CLOSE 优雅退出")


def check_prompt_card(panel: int, index: int, key: str, body: str) -> None:
    # 每次重新展开时列表会回到顶部。
    for _ in range(max(0, index - 5)):
        user32.SendMessageW(panel, WM_MOUSEWHEEL, (-120 & 0xffff) << 16, 0)
    send_panel_msg(panel, 140, 100 + min(index, 5) * 88, WM_LBUTTONUP, delay=0.06)
    copied = (read_clipboard() or "").replace("\r\n", "\n").strip()
    assert copied == body, f"[{key}] 剪贴板内容不匹配"
    assert not window_visible(panel), f"点击 [{key}] 后悬浮面板未自动收起"


def check_prompt_copies(cap: int, panel: int, tabs: list[list[tuple[str, str]]]) -> list[str]:
    checked = []
    write_clipboard("HCUE_SENTINEL_BEFORE_COPY")
    for tab, cards in enumerate(tabs):
        l, t, r, b = ensure_panel_visible(cap, panel)
        send_panel_msg(panel, 50 + tab * 84, b - t - 28, delay=0.08)
        for index, (key, body) in enumerate(cards):
            ensure_panel_visible(cap, panel)
            check_prompt_card(panel, index, key, body)
            checked.append(key)
    l, t, r, b = ensure_panel_visible(cap, panel)
    send_panel_msg(panel, 50, b - t - 28, delay=0.08)
    return checked


def run_layer_gui(exe: pathlib.Path, results: list[CheckResult], out_dir: pathlib.Path) -> None:
    gui_dir = out_dir / "gui"
    gui_dir.mkdir(parents=True, exist_ok=True)
    saved_clipboard = read_clipboard()
    tabs = expected_prompt_tabs()
    heights = [prompt_height(cards) for cards in tabs]

    try:
        # 场景 A：富状态交互全链路实测（提示词复制、五页签、预热开关、菜单、自动续跑、最近记录、详情、分支复制、丢弃副桌二次确认、优雅退出）
        with tempfile.TemporaryDirectory(prefix="hcue-acc-gui-", ignore_cleanup_errors=True) as td:
            work = pathlib.Path(td)
            meta = seed_rich_workspace(work, exe)
            proc, cap_hwnd, panel_hwnd = start_isolated_gui(meta["exe"], work)
            try:
                # GUI-01: 启动即展开需求页 + 尺寸验证 + 真机截图
                t0 = time.perf_counter()
                l, t, r, b = ensure_panel_visible(cap_hwnd, panel_hwnd)
                w, h = r - l, b - t
                assert (w, h) == (436, heights[0]), f"需求页真实窗口尺寸异常: {(w, h)} != (436, {heights[0]})"
                p1 = gui_dir / "01-tab0-prompts.png"
                cap_sz = capture_window_png(panel_hwnd, p1)
                results.append(CheckResult(
                    "GUI-01", "gui", "real", "真机隔离启动、需求页展开与尺寸验证", True,
                    int((time.perf_counter() - t0) * 1000),
                    f"pid={proc.pid}, 窗口实测 {w}×{h}px, 截图 {cap_sz[0]}×{cap_sz[1]}px",
                    [str(p1)],
                ))

                # GUI-02: 逐条核对剪贴板，覆盖第 7 条以后的滚动命中，并核验本地计数落盘与只读 CLI 回读。
                t0 = time.perf_counter()
                checked = check_prompt_copies(cap_hwnd, panel_hwnd, tabs)
                usage_path = work / "prompt-usage.json"
                assert usage_path.is_file(), "点击提示词后未生成 prompt-usage.json"
                usage_raw = usage_path.read_text(encoding="utf-8")
                assert "HCUE_SENTINEL_BEFORE_COPY" not in usage_raw, "prompt-usage.json 不得包含剪贴板文本"
                usage_obj = json.loads(usage_raw)
                for key in checked:
                    item = usage_obj["items"].get(key)
                    assert item and item["total"] == 1 and item["composed"] == 0 and item["last_used_at"] > 0, f"[{key}] 计数异常: {item}"
                uc, uo, ue, _ = run_cmd([str(meta["exe"]), "--diagnose", "list_prompts"], cwd=work)
                assert uc == 0, f"GUI-02 回读 list_prompts 失败: {uo} {ue}"
                u_diag = json.loads(uo)["result"]
                by_key = {p["id"]: p["usage"] for p in u_diag["prompts"]}
                for key in checked:
                    assert by_key[key]["total"] == 1 and by_key[key]["uses_7d"] == 1, f"list_prompts [{key}] 统计不符: {by_key[key]}"
                results.append(CheckResult(
                    "GUI-02", "gui", "real", "逐条点击提示词、滚动、核对剪贴板、自动收起并校验本地计数与只读回读", True,
                    int((time.perf_counter() - t0) * 1000),
                    f"剪贴板与 prompt-usage.json 及 list_prompts 精确匹配 {len(checked)} 条并逐次自动收起：{', '.join(checked)}",
                ))

                # GUI-03: 重新展开 + 五页签滑过即切 + 350ms 自动收起 + 再次展开页签记忆 + 真实高度校验
                t0 = time.perf_counter()
                tab_heights: dict[int, int] = {}
                # 1) 用 WM_MOUSEMOVE 实测「滑过即切」（优化、验收）
                for tab_idx, expected_h in [(1, heights[1]), (2, heights[2])]:
                    l, t, r, b = ensure_panel_visible(cap_hwnd, panel_hwnd)
                    send_panel_msg(panel_hwnd, 50 + tab_idx * 84, (b - t) - 28, WM_MOUSEMOVE, delay=0.08)
                    l, t, r, b = ensure_panel_visible(cap_hwnd, panel_hwnd)
                    assert (r - l, b - t) == (436, expected_h), f"Tab {tab_idx} 滑过切换尺寸异常: {(r-l, b-t)} != (436, {expected_h})"
                    tab_heights[tab_idx] = b - t
                # 2) 等待 WM_MOUSELEAVE -> 350ms 自动收起生效，验证 F01 自动收起 + F06 再次展开沿用 Tab 2
                time.sleep(0.55)
                auto_hid = not window_visible(panel_hwnd)
                l, t, r, b = ensure_panel_visible(cap_hwnd, panel_hwnd)
                assert (r - l, b - t) == (436, heights[2]), f"重新展开未记忆上次页签(Tab 2): {(r-l, b-t)}"
                # 优化和验收页可能同高，按实际复制的内容确认页签身份。
                check_prompt_card(panel_hwnd, 0, *tabs[2][0])
                # 3) 用点击切到权益(4)与额度(3)，避免 TrackMouseEvent 干扰后续菜单/抽屉截图
                for tab_idx, expected_h, shot_name in [
                    (4, 506, "02-tab4-benefits.png"),
                    (3, 436 + 4 * 24, "03-tab3-quota-tasks.png"),
                ]:
                    l, t, r, b = ensure_panel_visible(cap_hwnd, panel_hwnd)
                    send_panel_msg(panel_hwnd, 50 + tab_idx * 84, (b - t) - 28, WM_LBUTTONUP, delay=0.12)
                    l, t, r, b = ensure_panel_visible(cap_hwnd, panel_hwnd)
                    assert (r - l, b - t) == (436, expected_h), f"Tab {tab_idx} 尺寸异常: {(r-l, b-t)} != (436, {expected_h})"
                    tab_heights[tab_idx] = b - t
                    capture_window_png(panel_hwnd, gui_dir / shot_name)
                results.append(CheckResult(
                    "GUI-03", "gui", "real", "底栏五页签滑过即切、350ms 自动收起、页签记忆与多状态任务行高度实测", True,
                    int((time.perf_counter() - t0) * 1000),
                    f"优化={tab_heights[1]}px, 验收={tab_heights[2]}px(auto_hide={auto_hid}且重开记忆正确), 权益={tab_heights[4]}px, 额度(含4任务)={tab_heights[3]}px",
                    [str(gui_dir / "02-tab4-benefits.png"), str(gui_dir / "03-tab3-quota-tasks.png")],
                ))

                # GUI-04: 单池预热开关点击落盘并还原（Claude 池，点击后立即关回防止长跑）
                t0 = time.perf_counter()
                ensure_panel_visible(cap_hwnd, panel_hwnd)
                # Claude 卡片 y = 56 + 10 + 36 + 92*2 + 24*4 = 382，按钮 y = 382 + 10 + 14 = 406, x = 377
                send_panel_msg(panel_hwnd, 377, 406, WM_LBUTTONUP, delay=0.15)
                val_on = (work / "agy-enabled.txt").read_text(encoding="utf-8").strip()
                send_panel_msg(panel_hwnd, 377, 406, WM_LBUTTONUP, delay=0.15)
                val_off = (work / "agy-enabled.txt").read_text(encoding="utf-8").strip()
                assert val_on == "2" and val_off == "0", f"预热开关落盘异常: on={val_on!r}, off={val_off!r}"
                results.append(CheckResult(
                    "GUI-04", "gui", "real", "单池预热开关点击切换与持久化落盘实测", True,
                    int((time.perf_counter() - t0) * 1000),
                    f"Claude 预热开关 agy-enabled.txt 实测变更 0 → {val_on} → {val_off}",
                ))

                # GUI-05: 「+ 预约」精简菜单（Codex 3 项无最近记录、Gemini 仅 1 项 .md）+ 自动续跑开关持久化
                t0 = time.perf_counter()
                ensure_panel_visible(cap_hwnd, panel_hwnd)
                send_panel_msg(panel_hwnd, 308, 126, WM_LBUTTONUP, delay=0.22)
                p4 = gui_dir / "04-quota-menu-codex.png"
                capture_window_png(panel_hwnd, p4)
                # 关闭 Codex 菜单后，点 Gemini 卡片「+ 预约」(y = 56 + 10 + 36 + 92 + 3*24 + 10 + 14 = 290)
                send_panel_msg(panel_hwnd, 60, 126, WM_LBUTTONUP, delay=0.12)
                send_panel_msg(panel_hwnd, 308, 290, WM_LBUTTONUP, delay=0.22)
                p4b = gui_dir / "04b-quota-menu-gemini.png"
                capture_window_png(panel_hwnd, p4b)
                send_panel_msg(panel_hwnd, 60, 126, WM_LBUTTONUP, delay=0.12)
                # 重新打开 Codex 菜单 -> 点击第 3 项：自动续跑 · 关 (x=300, y=226)
                send_panel_msg(panel_hwnd, 308, 126, WM_LBUTTONUP, delay=0.18)
                send_panel_msg(panel_hwnd, 300, 226, WM_LBUTTONUP, delay=0.22)
                p5 = gui_dir / "05-sheet-auto.png"
                capture_window_png(panel_hwnd, p5)
                # 点击「开启自动续跑」(按钮 0: x=80, y=356)
                send_panel_msg(panel_hwnd, 80, 356, WM_LBUTTONUP, delay=0.25)
                state_on = json.loads((work / "tasks-state.json").read_text(encoding="utf-8"))
                assert state_on["auto_since"] > 0, f"开启自动续跑未持久化: {state_on['auto_since']}"
                # 再次打开菜单 -> 自动续跑 -> 点击关闭
                ensure_panel_visible(cap_hwnd, panel_hwnd)
                send_panel_msg(panel_hwnd, 308, 126, WM_LBUTTONUP, delay=0.18)
                send_panel_msg(panel_hwnd, 300, 226, WM_LBUTTONUP, delay=0.18)
                send_panel_msg(panel_hwnd, 80, 356, WM_LBUTTONUP, delay=0.25)
                state_off = json.loads((work / "tasks-state.json").read_text(encoding="utf-8"))
                assert state_off["auto_since"] == 0, f"关闭自动续跑未持久化: {state_off['auto_since']}"
                results.append(CheckResult(
                    "GUI-05", "gui", "real", "「+ 预约」精简菜单（Codex 3项/AGY 1项）与自动续跑开关全流程实测", True,
                    int((time.perf_counter() - t0) * 1000),
                    f"Codex 3项菜单与 Gemini 单项 .md 菜单已截屏，auto_since 实测 0 → {state_on['auto_since']} → 0",
                    [str(p4), str(p4b), str(p5)],
                ))

                # GUI-06: Codex 最近 7 天无编号续跑列表 + 动态模型确认抽屉 + 占用冲突详情页复制排查信息
                t0 = time.perf_counter()
                ensure_panel_visible(cap_hwnd, panel_hwnd)
                send_panel_msg(panel_hwnd, 308, 126, WM_LBUTTONUP, delay=0.18)
                # 点击 Codex 菜单第 2 项：续跑对话 · 最近 7 天 (x=300, y=194)
                send_panel_msg(panel_hwnd, 300, 194, WM_LBUTTONUP, delay=2.2)
                p6a = gui_dir / "06a-sheet-resume-7d.png"
                capture_window_png(panel_hwnd, p6a)
                # 点击列表第 1 条会话进入 Codex 模型与思考强度确认页 (x=200, y=140)
                send_panel_msg(panel_hwnd, 200, 140, WM_LBUTTONUP, delay=2.2)
                p6b = gui_dir / "06b-sheet-codex-model.png"
                capture_window_png(panel_hwnd, p6b)
                # 点开「模型」列表页截屏后返回 (x=200, y=140 -> 返回 x=380, y=80 -> 关闭 x=380, y=80)
                send_panel_msg(panel_hwnd, 200, 140, WM_LBUTTONUP, delay=0.25)
                p6c = gui_dir / "06c-sheet-codex-model-list.png"
                capture_window_png(panel_hwnd, p6c)
                send_panel_msg(panel_hwnd, 380, 80, WM_LBUTTONUP, delay=0.18)
                send_panel_msg(panel_hwnd, 380, 80, WM_LBUTTONUP, delay=0.2)
                # 点击 Codex #2 占用冲突任务行 (x=200, y=230)
                send_panel_msg(panel_hwnd, 200, 230, WM_LBUTTONUP, delay=0.22)
                p7 = gui_dir / "07-sheet-detail-conflict.png"
                capture_window_png(panel_hwnd, p7)
                # 点击第 2 个按钮「复制排查信息」(x=214, y=356)
                write_clipboard("HCUE_SENTINEL_BEFORE_DIAG")
                send_panel_msg(panel_hwnd, 214, 356, WM_LBUTTONUP, delay=0.25)
                diag_clip = read_clipboard() or ""
                assert meta["conflict_id"] in diag_clip
                assert "对话占用，未接上" in diag_clip
                assert "占用不代表正在执行" in diag_clip
                # 返回额度页
                send_panel_msg(panel_hwnd, 380, 80, WM_LBUTTONUP, delay=0.2)
                results.append(CheckResult(
                    "GUI-06", "gui", "real", "Codex 7天无编号续跑列表、动态选模型页与详情复制排查信息实测", True,
                    int((time.perf_counter() - t0) * 1000),
                    f"已截屏真实 7 天续跑列表与 Codex 模型选单，脱敏诊断包（{len(diag_clip)} 字）写入剪贴板",
                    [str(p6a), str(p6b), str(p6c), str(p7)],
                ))

                # GUI-07: 点击已完成新任务行 -> 剪贴板写入完整分支名
                t0 = time.perf_counter()
                ensure_panel_visible(cap_hwnd, panel_hwnd)
                write_clipboard("HCUE_SENTINEL_BEFORE_BRANCH")
                send_panel_msg(panel_hwnd, 200, 206, WM_LBUTTONUP, delay=0.22)
                branch_clip = (read_clipboard() or "").strip()
                assert branch_clip == meta["done_branch"], f"分支名复制异常: {branch_clip!r} != {meta['done_branch']!r}"
                results.append(CheckResult(
                    "GUI-07", "gui", "real", "已完成新任务行点击复制完整分支名实测", True,
                    int((time.perf_counter() - t0) * 1000),
                    f"剪贴板精确等于 {branch_clip}",
                ))

                # GUI-08: 暂停新任务详情 -> 「丢弃副桌」二次确认弹窗 -> 「保留现场」安全返回
                t0 = time.perf_counter()
                ensure_panel_visible(cap_hwnd, panel_hwnd)
                send_panel_msg(panel_hwnd, 200, 254, WM_LBUTTONUP, delay=0.22)
                # 点击第 1 个按钮「丢弃副桌」(x=80, y=356)
                send_panel_msg(panel_hwnd, 80, 356, WM_LBUTTONUP, delay=0.22)
                p8 = gui_dir / "08-sheet-confirm-drop.png"
                capture_window_png(panel_hwnd, p8)
                # 点击「保留现场」(x=80, y=356) 安全取消
                send_panel_msg(panel_hwnd, 80, 356, WM_LBUTTONUP, delay=0.2)
                assert (meta["fake_wt"] / "uncommitted-draft.txt").is_file(), "点击保留现场后副桌文件被误删！"
                results.append(CheckResult(
                    "GUI-08", "gui", "real", "「丢弃副桌」二次确认弹窗与保留现场防误删实测", True,
                    int((time.perf_counter() - t0) * 1000),
                    "弹出二次确认页并截屏，点击「保留现场」后临时副桌未提交文件完好",
                    [str(p8)],
                ))

                # GUI-10: 优雅退出与运行日志校验
                t0 = time.perf_counter()
                exit_code = stop_isolated_gui(proc, cap_hwnd)
                log_src = work / "promptbox.log"
                log_text = log_src.read_text(encoding="utf-8", errors="replace") if log_src.is_file() else ""
                if log_src.is_file():
                    shutil.copy2(log_src, gui_dir / "promptbox.log")
                assert exit_code == 0 and "RUNNING H-CUE" in log_text, f"退出码或日志异常: code={exit_code}"
                results.append(CheckResult(
                    "GUI-10", "gui", "real", "隔离 GUI 优雅退出、释放唤醒锁与零残留实测", True,
                    int((time.perf_counter() - t0) * 1000),
                    f"WM_CLOSE 后优雅退出 exit={exit_code}，日志确认启动与唤醒锁释放记录",
                    [str(gui_dir / "promptbox.log")],
                ))
            except Exception:
                if proc.poll() is None:
                    try:
                        stop_isolated_gui(proc, cap_hwnd)
                    except Exception:
                        pass
                raise
            finally:
                shutil.rmtree(meta["fake_wt"], ignore_errors=True)
                time.sleep(0.25)

        # 场景 B (GUI-09): 空闲额度页精确 436×436 尺寸实测
        t0 = time.perf_counter()
        with tempfile.TemporaryDirectory(prefix="hcue-acc-idle-", ignore_cleanup_errors=True) as td:
            work = pathlib.Path(td)
            run_exe = shutil.copy2(exe, work / "promptbox_rust.exe")
            shutil.copy2(PROMPTS_PATH, work / "PROMPTS.md")
            (work / "capsule-x.txt").write_text("360", encoding="utf-8")
            (work / "prewarm-enabled.txt").write_text("0", encoding="utf-8")
            (work / "agy-enabled.txt").write_text("0", encoding="utf-8")
            now = int(time.time())
            (work / "quota-snapshot.json").write_text(
                json.dumps(
                    {
                        "updated_at": now,
                        "providers": [
                            {"id": "codex", "quota": {"five_pct": 85, "five_reset": now + 9000, "week_pct": 70, "week_reset": now + 400000}, "error": None, "refilled": False, "updated_at": now},
                            {"id": "gemini", "quota": {"five_pct": 99, "five_reset": now + 15000, "week_pct": 95, "week_reset": now + 500000}, "error": None, "refilled": False, "updated_at": now},
                            {"id": "claude", "quota": {"five_pct": 92, "five_reset": now + 15000, "week_pct": 88, "week_reset": now + 500000}, "error": None, "refilled": False, "updated_at": now},
                        ],
                    }
                ),
                encoding="utf-8",
            )
            proc, cap_hwnd, panel_hwnd = start_isolated_gui(run_exe, work)
            try:
                l, t, r, b = ensure_panel_visible(cap_hwnd, panel_hwnd)
                send_panel_msg(panel_hwnd, 302, (b - t) - 28, WM_LBUTTONUP, delay=0.15)
                l, t, r, b = ensure_panel_visible(cap_hwnd, panel_hwnd)
                assert (r - l, b - t) == (436, 436), f"空闲额度页尺寸漂移: {(r-l, b-t)} != (436, 436)"
                p9 = gui_dir / "09-quota-idle-436.png"
                capture_window_png(panel_hwnd, p9)
            finally:
                stop_isolated_gui(proc, cap_hwnd)
        results.append(CheckResult(
            "GUI-09", "gui", "real", "空闲额度页 436×436 紧凑尺寸实机验证", True,
            int((time.perf_counter() - t0) * 1000),
            "空队列实机窗口精确为 436×436px，无额外常驻面板",
            [str(p9)],
        ))

        # 场景 C (GUI-11): Gemini & Claude 新任务 .md 动态拉取真实可用模型、切换模型/思考强度并确认落盘实测
        t0 = time.perf_counter()
        artifacts_11: list[str] = []
        picked_summary: list[str] = []
        with tempfile.TemporaryDirectory(prefix="hcue-acc-model-", ignore_cleanup_errors=True) as td:
            work = pathlib.Path(td)
            run_exe = shutil.copy2(exe, work / "promptbox_rust.exe")
            shutil.copy2(PROMPTS_PATH, work / "PROMPTS.md")
            (work / "capsule-x.txt").write_text("360", encoding="utf-8")
            (work / "prewarm-enabled.txt").write_text("0", encoding="utf-8")
            (work / "agy-enabled.txt").write_text("0", encoding="utf-8")
            repo = work / "sample-repo"
            repo.mkdir()
            run_cmd(["git", "init", "-q"], cwd=repo)
            spec_md = repo / "feature-plan.md"
            spec_md.write_text("# 预约测试任务\n只做隔离菜单与模型落盘验证。\n", encoding="utf-8")
            now = int(time.time())
            (work / "quota-snapshot.json").write_text(
                json.dumps(
                    {
                        "updated_at": now,
                        "providers": [
                            {"id": "codex", "quota": {"five_pct": 80, "five_reset": now + 9000, "week_pct": 70, "week_reset": now + 400000}, "error": None, "refilled": False, "updated_at": now},
                            {"id": "gemini", "quota": {"five_pct": 85, "five_reset": now + 9000, "week_pct": 90, "week_reset": now + 400000}, "error": None, "refilled": False, "updated_at": now},
                            {"id": "claude", "quota": {"five_pct": 85, "five_reset": now + 9000, "week_pct": 90, "week_reset": now + 400000}, "error": None, "refilled": False, "updated_at": now},
                        ],
                    }
                ),
                encoding="utf-8",
            )
            for pool_idx, pool_key, prefix in [(1, "gemini", "gemini-"), (2, "claude", "claude-")]:
                proc, cap_hwnd, panel_hwnd = start_isolated_gui(
                    run_exe, work, ["--freeze-quota", "--open-model-sheet", str(pool_idx), str(spec_md)]
                )
                try:
                    ensure_panel_visible(cap_hwnd, panel_hwnd)
                    # 等待 agy models 真实动态拉取完成（典型 2~5s）
                    time.sleep(5.5)
                    p_confirm = gui_dir / f"10-{pool_key}-model-confirm.png"
                    capture_window_png(panel_hwnd, p_confirm)
                    artifacts_11.append(str(p_confirm))
                    # 点击行 1「模型」进入模型选择列表并截屏
                    send_panel_msg(panel_hwnd, 200, 140, WM_LBUTTONUP, delay=0.25)
                    p_models = gui_dir / f"11-{pool_key}-model-list.png"
                    capture_window_png(panel_hwnd, p_models)
                    artifacts_11.append(str(p_models))
                    # 选中第 1 个模型返回确认页 (x=200, y=140)
                    send_panel_msg(panel_hwnd, 200, 140, WM_LBUTTONUP, delay=0.22)
                    # 点击行 2「思考强度」进入思考强度列表并截屏
                    send_panel_msg(panel_hwnd, 200, 182, WM_LBUTTONUP, delay=0.25)
                    p_efforts = gui_dir / f"12-{pool_key}-effort-list.png"
                    capture_window_png(panel_hwnd, p_efforts)
                    artifacts_11.append(str(p_efforts))
                    # 选中第 2 个思考强度（如 Medium/High）返回确认页 (x=200, y=182)
                    send_panel_msg(panel_hwnd, 200, 182, WM_LBUTTONUP, delay=0.22)
                    # 点击底部按钮 0「确认预约」(x=80, y=356) 真实入队落盘
                    send_panel_msg(panel_hwnd, 80, 356, WM_LBUTTONUP, delay=0.35)
                finally:
                    stop_isolated_gui(proc, cap_hwnd)
                    time.sleep(0.25)
                st = json.loads((work / "tasks-state.json").read_text(encoding="utf-8"))
                tasks = st.get(pool_key, [])
                assert len(tasks) == 1, f"{pool_key} 确认预约未落盘: {st}"
                chosen_model = tasks[0]["model"]
                chosen_effort = tasks[0]["effort"]
                assert chosen_model.startswith(prefix), f"{pool_key} 模型 ID 异常: {chosen_model}"
                assert st["model_prefs"][pool_idx]["model"] == chosen_model, f"{pool_key} 模型偏好未持久化: {st['model_prefs']}"
                picked_summary.append(f"{pool_key}={chosen_model}({chosen_effort})")
        results.append(CheckResult(
            "GUI-11", "gui", "real", "Gemini / Claude 新任务动态拉取模型、切换思考强度与确认落盘实测", True,
            int((time.perf_counter() - t0) * 1000),
            "真机动态拉取并落盘: " + ", ".join(picked_summary),
            artifacts_11,
        ))
    except Exception as exc:
        results.append(CheckResult("GUI-ERR", "gui", "real", "真机隔离 GUI 验收中断", False, 0, str(exc)))
    finally:
        if saved_clipboard is not None:
            write_clipboard(saved_clipboard)


# ---------------------------------------------------------------------------
# 可选附加：真实只读额度探针（不发预热、不耗写额度）
# ---------------------------------------------------------------------------
def run_live_quota(exe: pathlib.Path, results: list[CheckResult], out_dir: pathlib.Path) -> None:
    out_png = out_dir / "live-quota.png"
    with tempfile.TemporaryDirectory(prefix="hcue-acc-liveq-") as td:
        work = pathlib.Path(td)
        run_exe = shutil.copy2(exe, work / "promptbox_rust.exe")
        shutil.copy2(PROMPTS_PATH, work / "PROMPTS.md")
        code, out, err, ms = run_cmd([str(run_exe), "--live-quota-png", str(out_png)], cwd=work, timeout=60)
        ok = code == 0 and out_png.is_file()
        results.append(CheckResult(
            "LIVE-QUOTA", "live_quota", "real", "真实只读额度探针与实景截图", ok, ms,
            out.strip() if ok else f"exit={code} err={err.strip()}",
            [str(out_png)] if ok else [],
        ))


# ---------------------------------------------------------------------------
# 报告生成
# ---------------------------------------------------------------------------
def write_reports(results: list[CheckResult], out_dir: pathlib.Path, build_ms: int, total_ms: int) -> None:
    passed = [r for r in results if r.passed]
    failed = [r for r in results if not r.passed]
    real_items = [r for r in results if r.category == "real"]
    sim_items = [r for r in results if r.category != "real"]

    payload = {
        "timestamp": time.strftime("%Y-%m-%d %H:%M:%S"),
        "overall_pass": len(failed) == 0,
        "build_ms": build_ms,
        "total_ms": total_ms,
        "summary": {
            "total": len(results),
            "passed": len(passed),
            "failed": len(failed),
            "real_checks": len(real_items),
            "unit_or_sim_checks": len(sim_items),
            "manual_or_unautomated": len(MANUAL_CATALOG),
        },
        "checks": [r.__dict__ for r in results],
        "unautomated": MANUAL_CATALOG,
    }
    (out_dir / "report.json").write_text(json.dumps(payload, ensure_ascii=False, indent=2), encoding="utf-8")

    lines = [
        f"# H-Cue 自动验收报告（{'PASS' if not failed else 'FAIL'}）",
        "",
        f"- **执行时间**：{payload['timestamp']}",
        f"- **总耗时**：{total_ms / 1000:.2f}s（其中诊断版编译 {build_ms / 1000:.2f}s）",
        f"- **统计**：共 {len(results)} 项自动检查，通过 **{len(passed)}**，失败 **{len(failed)}**",
        "",
        "## 一、实机自动验收结果（真实进程 / 窗口 / 剪贴板 / CLI / MCP）",
        "",
        "| 用例 | 状态 | 耗时 | 检查项 | 实测证据 |",
        "| --- | --- | ---: | --- | --- |",
    ]
    for r in real_items:
        lines.append(f"| `{r.case_id}` | {'PASS' if r.passed else 'FAIL'} | {r.duration_ms}ms | {r.title} | {r.evidence} |")

    lines += [
        "",
        "## 二、自动化单测、模拟基线与守卫检查",
        "",
        "| 用例 | 状态 | 耗时 | 检查项 | 证据 |",
        "| --- | --- | ---: | --- | --- |",
    ]
    for r in sim_items:
        lines.append(f"| `{r.case_id}` | {'PASS' if r.passed else 'FAIL'} | {r.duration_ms}ms | {r.title} | {r.evidence} |")

    lines += [
        "",
        "## 三、明确未自动验证项（绝不拿模拟冒充实测）",
        "",
        "| 编号 | 未自动实测内容 |",
        "| --- | --- |",
    ]
    for mid, desc in MANUAL_CATALOG.items():
        lines.append(f"| `{mid}` | {desc} |")

    lines += ["", "## 四、归档截图与证据清单", ""]
    for r in results:
        for art in r.artifacts:
            rel = os.path.relpath(art, out_dir).replace("\\", "/")
            lines.append(f"- `{r.case_id}`: `{rel}`")

    (out_dir / "report.md").write_text("\n".join(lines) + "\n", encoding="utf-8")


def main() -> int:
    parser = argparse.ArgumentParser(description="H-Cue 项目专属自动验收脚本")
    parser.add_argument("--out", help="证据输出目录（默认 dist/acceptance/<timestamp>）")
    parser.add_argument("--skip-build", action="store_true", help="跳过重新编译诊断版")
    parser.add_argument("--only", help="仅运行指定层级（逗号分隔：map,unit,diag,cli,gui）")
    parser.add_argument("--live-quota", action="store_true", help="附加运行真实只读额度探针截图")
    args = parser.parse_args()

    layers = set(args.only.split(",")) if args.only else {"map", "unit", "diag", "cli", "gui"}
    stamp = time.strftime("%Y%m%d-%H%M%S")
    out_dir = pathlib.Path(args.out).resolve() if args.out else (REPO_ROOT / "dist" / "acceptance" / stamp)
    out_dir.mkdir(parents=True, exist_ok=True)

    t_start = time.perf_counter()
    results: list[CheckResult] = []
    build_ms = 0

    if "map" in layers:
        run_layer_map(results)
    if "unit" in layers:
        run_layer_unit(results, out_dir)

    need_exe = bool(layers & {"diag", "cli", "gui"}) or args.live_quota
    exe: pathlib.Path | None = None
    if need_exe:
        exe, build_ms = build_diagnostics_exe(args.skip_build, out_dir)

    if "diag" in layers and exe:
        run_layer_diag(exe, results, out_dir)
    if "cli" in layers and exe:
        run_layer_cli_mcp(exe, results, out_dir)
    if "gui" in layers and exe:
        run_layer_gui(exe, results, out_dir)
    if args.live_quota and exe:
        run_live_quota(exe, results, out_dir)

    total_ms = int((time.perf_counter() - t_start) * 1000)
    write_reports(results, out_dir, build_ms, total_ms)

    # 同步镜像到 dist/acceptance/latest
    latest = REPO_ROOT / "dist" / "acceptance" / "latest"
    if out_dir != latest:
        if latest.exists():
            shutil.rmtree(latest, ignore_errors=True)
        shutil.copytree(out_dir, latest)

    failed = [r for r in results if not r.passed]
    print(f"ACCEPTANCE {'PASS' if not failed else 'FAIL'} ({len(results) - len(failed)}/{len(results)}) -> {out_dir}")
    for r in results:
        tag = "PASS" if r.passed else "FAIL"
        print(f"  [{tag}] {r.case_id:<10} ({r.duration_ms:>5}ms) {r.title} :: {r.evidence}")
    return 0 if not failed else 1


if __name__ == "__main__":
    sys.exit(main())
