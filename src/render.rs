use promptbox_rust::task::{Pools, Status, Task};
use std::{collections::HashMap, ptr::null_mut, slice};
#[cfg(feature = "diagnostics")]
use std::{fs::File, path::Path};
use windows_sys::Win32::{Foundation::*, Graphics::Gdi::*, UI::WindowsAndMessaging::*};
use promptbox_rust::{
    quota::{
        self, CapsuleState, ProviderId, ProviderSnapshot, QuotaSnapshot, RouterLevel,
    },
    Benefit, Prompt, TAB_BENEFITS, TAB_QUOTA, TABS,
};

pub const W: i32 = 436;
pub const CAP_W: i32 = 116;
pub const CAP_H: i32 = 30;
pub const HEADER: i32 = 56;
pub const ROW: i32 = 88;
pub const BENEFIT_ROW: i32 = 64;
pub const BENEFIT_PAD_TOP: i32 = 6;
pub const QUOTA_ROUTER_H: i32 = 36;
pub const QUOTA_CARD_H: i32 = 92;
pub const QUOTA_BODY_H: i32 = 10 + QUOTA_ROUTER_H + 3 * QUOTA_CARD_H + 4;
pub const FOOTER: i32 = 54;
pub const MAX_ROWS: usize = 6;

const ACTION_X: i32 = W - 72;
const ACTION_W: i32 = 56;
const ACTION_Y: i32 = 12;
const ACTION_H: i32 = 32;

const TAB_X: i32 = 10;
const TAB_W: i32 = 80;
const TAB_GAP: i32 = 4;
const TAB_STRIDE: i32 = TAB_W + TAB_GAP;
const TAB_Y: i32 = 9;
const TAB_H: i32 = 35;
const CARD_X: i32 = 12;

const WARM_BTN_W: i32 = 74;
const WARM_BTN_H: i32 = 28;
const WARM_BTN_X: i32 = W - 22 - WARM_BTN_W;

const PANEL: u32 = 0x252830;
const BORDER: u32 = 0x3f4550;
const TEXT: u32 = 0xf5f6f9;
const MUTED: u32 = 0x9fa9b8;
const CYAN: u32 = 0x65cce6;
const HOVER: u32 = 0x353a44;
const LINE: u32 = 0x333842;
const BTN_IDLE: u32 = 0x30343e;
const BTN_ON: u32 = 0x344148;
const TAB_ON: u32 = 0x344b57;
const GREEN: u32 = 0x68dfa0;
const AMBER: u32 = 0xf2b866;
const RED: u32 = 0xff7c82;
const TICK: u32 = 0xe6edf7;
const TRACK: u32 = 0x363c48;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    None,
    Tab(usize),
    Card(usize),
    Benefit(usize),
    WarmToggle(usize),
    Arm(usize),
    Pick(usize, bool),
    TaskAction(usize, usize, bool),
    CopyBranch(usize, usize),
    Detail(usize, usize),
    Auto(usize),
    Sheet(usize),
    Action,
}

pub fn displayed(items: &[Prompt], stage: usize, scroll: usize) -> Vec<usize> {
    items.iter().enumerate().filter(|(_, p)| p.stage == stage).map(|(i, _)| i).skip(scroll).take(MAX_ROWS).collect()
}

pub fn panel_height(tab: usize, display_len: usize, benefits_len: usize) -> i32 {
    if tab == TAB_QUOTA {
        HEADER + QUOTA_BODY_H + FOOTER
    } else if tab == TAB_BENEFITS {
        HEADER + BENEFIT_PAD_TOP + (benefits_len.max(1) as i32) * BENEFIT_ROW + BENEFIT_PAD_TOP + FOOTER
    } else {
        HEADER + (display_len.max(1) as i32) * ROW + FOOTER
    }
}


const ARM_X: i32 = WARM_BTN_X - 58;
const SLOT: i32 = 24;
const MAX_BODY: i32 = 530;
fn content(pools: &Pools) -> i32 {
    QUOTA_BODY_H + SLOT * pools.iter().map(|p|p.len() as i32).sum::<i32>()
}
pub fn max_scroll(pools: &Pools) -> usize { (content(pools) - MAX_BODY).max(0) as usize }
fn extra(tab: usize, pools: &Pools) -> i32 {
    if tab == TAB_QUOTA { content(pools).min(MAX_BODY) - QUOTA_BODY_H } else { 0 }
}
fn card_y(i: usize, pools: &Pools, scroll: usize) -> i32 {
    10 + QUOTA_ROUTER_H + QUOTA_CARD_H * i as i32 +
        SLOT * pools[..i].iter().map(|p|p.len() as i32).sum::<i32>() - scroll as i32
}
fn menu_count(pool: usize) -> usize {
    if pool == 0 { 3 } else { 1 }
}
fn menu_height(pool: usize) -> i32 {
    8 + menu_count(pool) as i32 * 32
}
fn menu_y(i: usize, pools: &Pools, scroll: usize) -> i32 {
    let y = card_y(i, pools, scroll);
    let mh = menu_height(i);
    if y + 40 + mh + 6 <= content(pools).min(MAX_BODY) { y + 40 } else { (y - mh + 4).max(4) }
}
#[cfg(test)]
fn hit(x:i32,y:i32,tab:usize,display:&[usize],benefits_len:usize)->Hit {
    panel_hit(x,y,tab,display,benefits_len,&Pools::default(),0,None)
}
pub fn panel_hit(x: i32, y: i32, tab: usize, display: &[usize], benefits_len: usize,
                 pools: &Pools, scroll: usize, menu: Option<usize>) -> Hit {
    let h = panel_height(tab, display.len(), benefits_len) + extra(tab,pools);
    if let Some(i)=menu {
        let dy=y-HEADER-menu_y(i,pools,scroll);
        let count = menu_count(i) as i32;
        return if (192..414).contains(&x) && (4..4 + count * 32).contains(&dy) {
            let idx = ((dy - 4) / 32) as usize;
            if i == 0 {
                [Hit::Pick(0, true), Hit::Pick(0, false), Hit::Auto(0)][idx]
            } else {
                Hit::Pick(i, true)
            }
        } else { Hit::None }
    }
    let footer = h - FOOTER;
    if x >= ACTION_X && x < ACTION_X + ACTION_W && y >= ACTION_Y && y < ACTION_Y + ACTION_H {
        return Hit::Action;
    }
    if y >= footer + TAB_Y && y < footer + TAB_Y + TAB_H && x >= TAB_X && x < TAB_X + 5 * TAB_STRIDE - TAB_GAP {
        let rel = x - TAB_X;
        let idx = (rel / TAB_STRIDE) as usize;
        if idx < 5 && (rel % TAB_STRIDE) < TAB_W {
            return Hit::Tab(idx);
        }
    }
    if y >= HEADER && y < footer {
        if tab == TAB_QUOTA {
            for i in 0..3 {
                let card_y = HEADER + card_y(i,pools,scroll);
                let btn_y = card_y + 10;
                if (ARM_X..ARM_X+52).contains(&x) && (btn_y..btn_y+28).contains(&y) { return Hit::Arm(i); }
                let dy=y-card_y-QUOTA_CARD_H;
                if dy>=0 && (22..414).contains(&x) {
                    let row=(dy/SLOT) as usize;
                    if let Some(t)=pools[i].get(row) {
                        if t.status==Status::Paused && (322..388).contains(&x) {return Hit::TaskAction(i,row,true)}
                        if x>=if t.status==Status::Paused {388} else {370} {return Hit::TaskAction(i,row,false)}
                        if t.status==Status::Done && !t.branch.is_empty() {return Hit::CopyBranch(i,row)}
                        return Hit::Detail(i,row)
                    }
                }
                if x >= WARM_BTN_X && x < WARM_BTN_X + WARM_BTN_W && y >= btn_y && y < btn_y + WARM_BTN_H {
                    return Hit::WarmToggle(i);
                }
            }
        } else if tab == TAB_BENEFITS {
            if x >= CARD_X && x < W - CARD_X && y >= HEADER + BENEFIT_PAD_TOP {
                let row = ((y - HEADER - BENEFIT_PAD_TOP) / BENEFIT_ROW) as usize;
                if row < benefits_len {
                    return Hit::Benefit(row);
                }
            }
        } else if x >= CARD_X && x < W - CARD_X {
            let row = ((y - HEADER) / ROW) as usize;
            if row < display.len() {
                return Hit::Card(display[row]);
            }
        }
    }
    Hit::None
}

fn no_start(c: char) -> bool { "，。！？、；：,.!?;:%％‰…）】》」』〕〉”’］｝)]}・·—～".contains(c) }
fn no_end(c: char) -> bool { "（【《「『〔〈“‘［｛([{".contains(c) }

// Fit real glyph widths. Once the first line is full, obey Chinese line-break rules.
fn fit_end(chars: &[char], start: usize, suffix: &str, fits: &mut impl FnMut(&str) -> bool) -> usize {
    let mut lo = start;
    let mut hi = chars.len();
    while lo < hi {
        let mid = lo + (hi - lo + 1) / 2;
        let mut s = chars[start..mid].iter().collect::<String>();
        s.push_str(suffix);
        if fits(&s) { lo = mid } else { hi = mid - 1 }
    }
    lo
}

fn trim_spaces(chars: &[char], mut i: usize) -> usize {
    while i < chars.len() && chars[i].is_whitespace() { i += 1 }
    i
}

pub fn preview_lines(body: &str, mut fits: impl FnMut(&str) -> bool) -> [String; 2] {
    let text = body.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars = text.chars().collect::<Vec<_>>();
    let mut lines = [String::new(), String::new()];
    if chars.is_empty() { return lines; }
    let raw = fit_end(&chars, 0, "", &mut fits);
    let mut end = raw;
    if end < chars.len() {
        while end > 0 {
            let prev = chars[..end].iter().rev().find(|c| !c.is_whitespace()).copied();
            let next = chars.get(trim_spaces(&chars, end)).copied();
            if !prev.is_some_and(no_end) && !next.is_some_and(no_start) { break; }
            end -= 1;
        }
        if end == 0 { end = raw; }
    }
    lines[0] = chars[..end].iter().collect::<String>().trim_end().to_owned();
    let start = trim_spaces(&chars, end);
    if start >= chars.len() { return lines; }
    let full = fit_end(&chars, start, "", &mut fits);
    if full == chars.len() {
        lines[1] = chars[start..].iter().collect();
        return lines;
    }
    let mut end = fit_end(&chars, start, "…", &mut fits);
    while end > start && (chars[end - 1].is_whitespace() || no_end(chars[end - 1])) { end -= 1; }
    lines[1] = chars[start..end].iter().collect::<String>();
    lines[1].push('…');
    lines
}

pub struct Surface {
    pub w: i32,
    pub h: i32,
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u32,
    fonts: HashMap<(i32, bool), HFONT>,
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

impl Surface {
    pub unsafe fn new(w: i32, h: i32) -> Result<Self, String> {
        let dc = CreateCompatibleDC(null_mut());
        if dc.is_null() { return Err("CreateCompatibleDC".into()); }
        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = w;
        info.bmiHeader.biHeight = -h;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        info.bmiHeader.biCompression = BI_RGB;
        let mut bits = null_mut();
        let bmp = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        if bmp.is_null() || bits.is_null() { DeleteDC(dc); return Err("CreateDIBSection".into()); }
        let old = SelectObject(dc, bmp as HGDIOBJ);
        let mut s = Self { w, h, dc, bmp, old, bits: bits as *mut u32, fonts: HashMap::new() };
        s.pixels().fill(0);
        Ok(s)
    }

    fn pixels(&mut self) -> &mut [u32] {
        unsafe { slice::from_raw_parts_mut(self.bits, (self.w * self.h) as usize) }
    }

    fn over(dst: u32, rgb: u32, a: u8) -> u32 {
        let a = a as u32;
        let inv = 255 - a;
        let da = (dst >> 24) & 255;
        let al = a + (da * inv + 127) / 255;
        let component = |shift: u32| (((rgb >> shift) & 255) * a + ((dst >> shift) & 255) * inv + 127) / 255;
        (al << 24) | (component(16) << 16) | (component(8) << 8) | component(0)
    }

    pub fn round(&mut self, x: i32, y: i32, w: i32, h: i32, rad: f32, c: u32) {
        if w <= 0 || h <= 0 { return; }
        let sw = self.w;
        let sh = self.h;
        let px = self.pixels();
        let cx = x as f32 + w as f32 / 2.0;
        let cy = y as f32 + h as f32 / 2.0;
        let hx = (w as f32 / 2.0 - rad).max(0.0);
        let hy = (h as f32 / 2.0 - rad).max(0.0);
        for yy in y.max(0)..(y + h).min(sh) {
            for xx in x.max(0)..(x + w).min(sw) {
                let qx = (xx as f32 + 0.5 - cx).abs() - hx;
                let qy = (yy as f32 + 0.5 - cy).abs() - hy;
                let d = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - rad;
                let a = ((0.5 - d).clamp(0.0, 1.0) * 255.0).round() as u8;
                if a > 0 {
                    let i = (yy * sw + xx) as usize;
                    px[i] = Self::over(px[i], c, a);
                }
            }
        }
    }

    unsafe fn font(&mut self, size: i32, bold: bool) -> HFONT {
        let face = wide("Microsoft YaHei UI");
        // Microsoft YaHei UI 在 GDI 小字号下用 600 容易触发偏厚合成加粗；
        // 小字号按钮/页签优先使用 400 保持清晰锐利，标题使用原生 Bold (700)。
        let weight = if bold { if size >= 14 { 700 } else { 400 } } else { 400 };
        *self.fonts.entry((size, bold)).or_insert_with(|| {
            CreateFontW(
                -size, 0, 0, 0, weight, 0, 0, 0,
                DEFAULT_CHARSET as u32, OUT_DEFAULT_PRECIS as u32, CLIP_DEFAULT_PRECIS as u32,
                ANTIALIASED_QUALITY as u32, DEFAULT_PITCH as u32, face.as_ptr(),
            )
        })
    }

    unsafe fn measure(&mut self, text: &str, size: i32, bold: bool) -> i32 {
        let font = self.font(size, bold);
        if font.is_null() { return i32::MAX; }
        let old = SelectObject(self.dc, font as HGDIOBJ);
        let t = wide(text);
        let mut extent = SIZE { cx: 0, cy: 0 };
        let ok = GetTextExtentPoint32W(self.dc, t.as_ptr(), (t.len() - 1) as i32, &mut extent);
        SelectObject(self.dc, old);
        if ok != 0 { extent.cx } else { i32::MAX }
    }

    pub unsafe fn text_aligned(&mut self, s: &str, x: i32, y: i32, w: i32, h: i32, size: i32, bold: bool, c: u32, align: u32) {
        if w <= 0 || h <= 0 || s.is_empty() { return; }
        let font = self.font(size, bold);
        if font.is_null() { return; }
        let old = SelectObject(self.dc, font as HGDIOBJ);
        SetBkMode(self.dc, TRANSPARENT as i32);
        SetTextColor(self.dc, ((c & 255) << 16) | (c & 0xff00) | ((c >> 16) & 255));
        let mut r = RECT { left: x, top: y, right: x + w, bottom: y + h };
        let txt = wide(s);
        let format = DT_NOPREFIX | DT_END_ELLIPSIS | DT_SINGLELINE | DT_VCENTER | align;
        DrawTextW(self.dc, txt.as_ptr(), (txt.len() - 1) as i32, &mut r, format);
        SelectObject(self.dc, old);
        GdiFlush();
        // GDI can zero alpha while rasterizing glyphs. Text is only placed inside fully opaque content areas.
        let sw = self.w;
        let sh = self.h;
        let px = self.pixels();
        for yy in y.max(0)..(y + h).min(sh) {
            for xx in x.max(0)..(x + w).min(sw) {
                px[(yy * sw + xx) as usize] |= 0xff000000;
            }
        }
    }

    pub unsafe fn text(&mut self, s: &str, x: i32, y: i32, w: i32, h: i32, size: i32, bold: bool, c: u32, center: bool) {
        self.text_aligned(s, x, y, w, h, size, bold, c, if center { DT_CENTER } else { DT_LEFT });
    }

    pub unsafe fn update(&self, hwnd: HWND, x: i32, y: i32) -> bool {
        let pt = POINT { x, y };
        let src = POINT { x: 0, y: 0 };
        let size = SIZE { cx: self.w, cy: self.h };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let dc = GetDC(null_mut());
        let ok = UpdateLayeredWindow(hwnd, dc, &pt, &size, self.dc, &src, 0, &blend, ULW_ALPHA) != 0;
        ReleaseDC(null_mut(), dc);
        ok
    }

    #[cfg(feature = "diagnostics")]
    pub fn png(&mut self, path: &Path) -> Result<(), String> {
        let w = self.w as u32;
        let h = self.h as u32;
        let mut buf = Vec::with_capacity((w * h * 4) as usize);
        for &v in self.pixels().iter() {
            let a = (v >> 24) & 255;
            for shift in [16, 8, 0] {
                buf.push(if a == 0 { 0 } else { (((v >> shift) & 255) * 255 / a).min(255) as u8 });
            }
            buf.push(a as u8);
        }
        let f = File::create(path).map_err(|e| e.to_string())?;
        let mut enc = png::Encoder::new(f, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header().map_err(|e| e.to_string())?.write_image_data(&buf).map_err(|e| e.to_string())
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            for (_, font) in self.fonts.drain() { DeleteObject(font as HGDIOBJ); }
            DeleteObject(self.bmp as HGDIOBJ);
            DeleteDC(self.dc);
        }
    }
}

#[cfg(any(test,feature="diagnostics"))]
pub unsafe fn capsule(hover: bool, state: CapsuleState) -> Result<Surface, String> {
    capsule_frame(hover,state,None)
}

pub unsafe fn capsule_frame(hover: bool, state: CapsuleState, elapsed: Option<u128>) -> Result<Surface, String> {
    let mut s = Surface::new(CAP_W, CAP_H)?;
    s.round(0, 0, CAP_W, CAP_H, 15.0, if hover { 0x5b7595 } else { 0x465d7b });
    let label = "AI工具箱";
    let text_w = s.measure(label, 13, true).clamp(1, CAP_W - 28);
    let group_w = 7 + 5 + text_w;
    let x = (CAP_W - group_w) / 2;
    let mut color=state.color();
    if let (CapsuleState::TaskActive,Some(ms))=(state,elapsed) {
        let phase=(ms%1200) as f32 * std::f32::consts::TAU / 1200.;
        let alpha=((0.65+0.35*phase.cos())*255.).round() as u8;
        color=Surface::over(if hover {0xff5b7595} else {0xff465d7b},color,alpha) & 0xffffff;
    }
    s.round(x, 11, 7, 7, 3.5, color);
    s.text(label, x + 12, 4, text_w + 2, 22, 13, true, TEXT, false);
    Ok(s)
}

pub struct PanelData<'a> {
    pub items: &'a [Prompt],
    pub benefits: &'a [Benefit],
    pub tab: usize,
    pub scroll: usize,
    pub hover: Hit,
    pub busy: bool,
    pub status: &'a str,
    pub status_accent: bool,
    pub pools: &'a Pools,
    pub menu: Option<usize>,
    pub auto: bool,
    pub sheet: Option<&'a crate::sheet::Sheet>,
    pub quota: &'a QuotaSnapshot,
    pub warm_enabled: [bool; 3],
    pub refilled_ack: bool,
    pub now: u64,
}

unsafe fn draw_quota_body(
    s: &mut Surface,
    data: &PanelData<'_>,
    weekday_fn: fn(u64) -> String,
) {
    let (snap,warm_enabled,hover,refilled_ack,now)=(data.quota,data.warm_enabled,data.hover,data.refilled_ack,data.now);
    let scroll=data.scroll.min(max_scroll(data.pools));
    let route = quota::compute_smart_router(&snap.providers, now);
    let (bg, border, fg, dot) = match route.level {
        RouterLevel::Ok => (0x2b3841, 0x345562, 0xdcf4fb, CYAN),
        RouterLevel::Warn => (0x393635, 0x68563f, 0xfae3be, AMBER),
        RouterLevel::Danger => (0x3c3138, 0x6e4449, 0xffd6d8, RED),
    };
    let strip_y = 8 - scroll as i32;
    s.round(14, strip_y, W - 28, 28, 7.0, border);
    s.round(15, strip_y + 1, W - 30, 26, 6.0, bg);
    s.round(25, strip_y + 11, 6, 6, 3.0, dot);
    s.text(&route.text, 37, strip_y, W - 62, 28, 12, false, fg, false);

    for i in 0..3 {
        let p: &ProviderSnapshot = &snap.providers[i];
        let id = ProviderId::ALL[i];
        let y=card_y(i,data.pools,scroll);
        let mut waiting=false;
        for (row,t) in data.pools[i].iter().enumerate(){
            let top=y+QUOTA_CARD_H+row as i32*SLOT;
            if top+SLOT>0 && top<s.h {draw_task(s,t,top,i,row,waiting,hover);}
            waiting |= t.pending();
        }
        if y>=s.h || y+QUOTA_CARD_H<=0 {continue}
        if i > 0 {
            s.round(22, y, W - 44, 1, 0.0, LINE);
        }

        // 标题 + 状态标签
        let name = id.name();
        let name_w = s.measure(name, 14, true).min(120);
        s.text(name, 22, y + 12, name_w + 4, 24, 14, true, TEXT, false);
        if let Some(err) = &p.error {
            s.text(err, 22 + name_w + 10, y + 12, 180, 24, 12, false, RED, false);
        } else if p.refilled && !refilled_ack {
            s.text("刚回血", 22 + name_w + 10, y + 12, 120, 24, 12, false, CYAN, false);
        }

        // 右侧独立预热开/关按钮
        let on = warm_enabled[i];
        let btn_bg = if hover == Hit::WarmToggle(i) {
            HOVER
        } else if on {
            BTN_ON
        } else {
            BTN_IDLE
        };
        let btn_y = y + 10;
        let over=hover==Hit::Arm(i) || data.menu==Some(i);
        s.round(ARM_X,btn_y,52,28,7.,if over{HOVER}else{BTN_IDLE});
        s.text("+ 预约",ARM_X,btn_y,52,28,12,false,if over{TEXT}else{MUTED},true);
        s.round(WARM_BTN_X, btn_y, WARM_BTN_W, WARM_BTN_H, 7.0, btn_bg);
        let mut dot_p = p.clone();
        if refilled_ack { dot_p.refilled = false; }
        let btn_dot = quota::provider_dot_color(&dot_p, on);
        s.round(WARM_BTN_X + 10, btn_y + 10, 7, 7, 3.5, btn_dot);
        s.text(
            if on { "预热开" } else { "预热关" },
            WARM_BTN_X + 20, btn_y, WARM_BTN_W - 24, WARM_BTN_H, 12, false,
            if on { TEXT } else { MUTED }, true,
        );

        // 主体水位条或大白话异常提示
        if p.error.is_some() {
            s.text("暂未获取到额度，恢复连接后自动更新", 22, y + 48, W - 44, 22, 12, false, MUTED, false);
            continue;
        }
        let Some(q) = p.quota else {
            s.text("正在读取额度…", 22, y + 48, W - 44, 22, 12, false, MUTED, false);
            continue;
        };

        let low = quota::is_low_pool(&q);
        let t_left = quota::week_time_left_pct(q.week_reset, now);
        let fast = quota::is_pace_fast(q.week_pct, t_left);
        let surplus = quota::is_pace_surplus(id, &q, now);
        let track_x = 66;
        let track_w = 176;
        let meta_x = 248;
        let meta_w = W - 22 - meta_x;

        // 5 小时行
        let y5 = y + 44;
        let h5_color = if low { AMBER } else if p.refilled && !refilled_ack { GREEN } else { CYAN };
        s.text("5小时", 22, y5, 42, 18, 12, false, MUTED, false);
        s.round(track_x, y5 + 6, track_w, 6, 3.0, TRACK);
        if q.five_pct > 0 {
            let fw = ((track_w as f32 * q.five_pct as f32) / 100.0).round().max(6.0).min(track_w as f32) as i32;
            s.round(track_x, y5 + 6, fw, 6, 3.0, h5_color);
        }
        let h5_meta = format!("剩 {}% · {}", q.five_pct, quota::format_five_countdown(q.five_pct, q.five_reset, now));
        s.text_aligned(&h5_meta, meta_x, y5, meta_w, 18, 12, false, if low { AMBER } else { TEXT }, DT_RIGHT);

        // 本周行
        let yw = y + 66;
        let week_color = if fast || low { AMBER } else if surplus { GREEN } else { CYAN };
        s.text("本周", 22, yw, 42, 18, 12, false, MUTED, false);
        s.round(track_x, yw + 6, track_w, 6, 3.0, TRACK);
        if q.week_pct > 0 {
            let fw = ((track_w as f32 * q.week_pct as f32) / 100.0).round().max(6.0).min(track_w as f32) as i32;
            s.round(track_x, yw + 6, fw, 6, 3.0, week_color);
        }
        if let Some(left) = t_left {
            let tick_x = track_x + (((track_w as f32 * left as f32) / 100.0).round() as i32 - 1).clamp(0, track_w - 2);
            s.round(tick_x, yw + 3, 2, 12, 1.0, TICK);
        }
        let week_day = q.week_reset.map(weekday_fn).unwrap_or_else(|| "本周重置".into());
        if fast {
            let prefix = format!("剩 {}% · {} · ", q.week_pct, week_day);
            let fast_w = s.measure("偏快", 12, false);
            s.text_aligned(&prefix, meta_x, yw, (meta_w - fast_w).max(0), 18, 12, false, MUTED, DT_RIGHT);
            s.text_aligned("偏快", meta_x + meta_w - fast_w, yw, fast_w + 2, 18, 12, false, AMBER, DT_RIGHT);
        } else if surplus {
            let prefix = format!("剩 {}% · {} · ", q.week_pct, week_day);
            let tag_w = s.measure("抓紧用", 12, false);
            s.text_aligned(&prefix, meta_x, yw, (meta_w - tag_w).max(0), 18, 12, false, MUTED, DT_RIGHT);
            s.text_aligned("抓紧用", meta_x + meta_w - tag_w, yw, tag_w + 2, 18, 12, false, GREEN, DT_RIGHT);
        } else {
            let w_meta = format!("剩 {}% · {}", q.week_pct, week_day);
            s.text_aligned(&w_meta, meta_x, yw, meta_w, 18, 12, false, MUTED, DT_RIGHT);
        }
    }
}

pub unsafe fn panel(data: &PanelData<'_>, weekday_fn: fn(u64) -> String) -> Result<Surface, String> {
    let display = if data.tab < 3 { displayed(data.items, data.tab, data.scroll) } else { Vec::new() };
    let h = panel_height(data.tab, display.len(), data.benefits.len()) + extra(data.tab,data.pools);
    let footer = h - FOOTER;
    let mut s = Surface::new(W, h)?;
    s.round(0, 0, W, h, 10.0, BORDER);
    s.round(1, 1, W - 2, h - 2, 9.0, PANEL);

    // 顶栏
    s.text("AI工具箱", 18, 12, 86, 32, 17, true, TEXT, false);
    if !data.status.is_empty() {
        s.text(data.status, 108, 13, ACTION_X - 116, 30, 12, false, if data.status_accent { CYAN } else { MUTED }, false);
    }
    let action_label = if data.tab == TAB_QUOTA { "刷新" } else { "同步" };
    s.round(ACTION_X, ACTION_Y, ACTION_W, ACTION_H, 7.0, if data.hover == Hit::Action && !data.busy { HOVER } else { BTN_IDLE });
    s.text(action_label, ACTION_X + 4, ACTION_Y, ACTION_W - 8, ACTION_H, 13, true, if data.busy { MUTED } else { TEXT }, true);
    s.round(16, HEADER - 1, W - 32, 1, 0.0, LINE);

    // 主体
    if data.tab == TAB_QUOTA {
        // Render into the viewport only. Both GDI text and pixel primitives are clipped.
        let mut body=Surface::new(W,footer-HEADER)?;
        body.pixels().fill(0xff000000|PANEL);
        draw_quota_body(&mut body,data,weekday_fn);
        if let Some(i)=data.menu {
            let y=menu_y(i,data.pools,data.scroll);
            let mh=menu_height(i);
            body.round(190,y,226,mh,9.,BORDER);
            body.round(191,y+1,224,mh-2,8.,0x21242b);
            if i == 0 {
                let auto=if data.auto{"自动续跑  ·  已开启"}else{"自动续跑  ·  关"};
                for (j,label) in ["新任务  ·  选择 .md","续跑对话  ·  最近 7 天",auto].iter().enumerate(){
                    let top=y+4+j as i32*32;
                    let over=data.hover==[Hit::Pick(0,true),Hit::Pick(0,false),Hit::Auto(0)][j];
                    if over {body.round(194,top,218,32,6.,HOVER)}
                    body.round(203,top+13,6,6,3.,match j{0=>CYAN,1=>AMBER,_ if data.auto=>GREEN,_=>MUTED});
                    body.text(label,217,top,193,32,12,false,TEXT,false);
                }
            } else {
                let top=y+4;
                if data.hover==Hit::Pick(i,true) {body.round(194,top,218,32,6.,HOVER)}
                body.round(203,top+13,6,6,3.,CYAN);
                body.text("新任务  ·  选择 .md",217,top,193,32,12,false,TEXT,false);
            }
        }
        let max=max_scroll(data.pools);
        if max>0 {
            let thumb=(body.h*body.h/content(data.pools)).max(20);
            let y=(body.h-thumb)*data.scroll.min(max) as i32/max as i32;
            body.round(W-7,y,3,thumb,1.5,0x526071);
        }
        if let Some(sheet)=data.sheet{
            body.pixels().fill(0xff000000|PANEL);
            sheet.draw(&mut body,data.hover);
        }
        for (row,src) in body.pixels().chunks_exact(W as usize).enumerate(){
            let off=(HEADER as usize + row)*W as usize;
            s.pixels()[off+1..off+W as usize-1].copy_from_slice(&src[1..W as usize-1]);
        }
    } else if data.tab == TAB_BENEFITS {
        for (row, b) in data.benefits.iter().enumerate() {
            let y = HEADER + BENEFIT_PAD_TOP + (row as i32) * BENEFIT_ROW;
            if data.hover == Hit::Benefit(row) {
                s.round(CARD_X, y + 3, W - 2 * CARD_X, BENEFIT_ROW - 6, 8.0, HOVER);
            }
            let badge_w = s.measure(&b.badge, 12, false).min(175);
            let title_w = (W - 48 - badge_w - 10).max(80);
            s.text(&b.title, 24, y + 10, title_w, 22, 14, true, TEXT, false);
            s.text_aligned(&b.badge, 24 + title_w + 10, y + 10, badge_w + 2, 22, 12, false, CYAN, DT_RIGHT);
            s.text(&b.desc, 24, y + 36, W - 48, 18, 12, false, MUTED, false);
            if row + 1 < data.benefits.len() {
                s.round(20, y + BENEFIT_ROW - 1, W - 40, 1, 0.0, LINE);
            }
        }
        if data.benefits.is_empty() {
            s.text("暂未配置独立权益入口", 20, HEADER + 14, W - 40, 48, 14, false, MUTED, true);
        }
    } else {
        for (row, &ix) in display.iter().enumerate() {
            let p = &data.items[ix];
            let y = HEADER + row as i32 * ROW;
            if data.hover == Hit::Card(ix) {
                s.round(CARD_X, y + 3, W - 2 * CARD_X, ROW - 6, 8.0, HOVER);
            }
            s.text(&p.title, 24, y + 9, W - 48, 22, 14, true, TEXT, false);
            let lines = preview_lines(&p.body, |t| s.measure(t, 13, false) <= W - 48);
            s.text(&lines[0], 24, y + 37, W - 48, 18, 13, false, MUTED, false);
            s.text(&lines[1], 24, y + 57, W - 48, 18, 13, false, MUTED, false);
            if row + 1 < display.len() {
                s.round(20, y + ROW - 1, W - 40, 1, 0.0, LINE);
            }
        }
        if display.is_empty() {
            s.text("此阶段还没有提示词", 20, HEADER + 14, W - 40, 48, 14, false, MUTED, true);
        }
    }

    // 底部五页签
    s.round(16, footer, W - 32, 1, 0.0, LINE);
    for (i, label) in TABS.iter().enumerate() {
        let x = TAB_X + i as i32 * TAB_STRIDE;
        let selected = i == data.tab;
        if selected || data.hover == Hit::Tab(i) {
            s.round(x, footer + TAB_Y, TAB_W, TAB_H, 7.0, if selected { TAB_ON } else { HOVER });
        }
        s.text(label, x + 2, footer + TAB_Y, TAB_W - 4, TAB_H, 13, selected, if selected { CYAN } else { MUTED }, true);
    }
    Ok(s)
}

#[cfg(test)]
mod layout_tests {
    use super::*;

    #[test]
    fn capsule_group_is_visually_centered() {
        for hover in [false, true] {
            let mut surface = unsafe { capsule(hover, CapsuleState::Off).unwrap() };
            let mut min = CAP_W;
            let mut max = -1;
            for (i, pixel) in surface.pixels().iter().enumerate() {
                if (pixel >> 8) & 255 >= 170 {
                    let x = i as i32 % CAP_W;
                    min = min.min(x);
                    max = max.max(x);
                }
            }
            let right = CAP_W - 1 - max;
            assert!(max >= min && (min - right).abs() <= 2, "hover={hover}; left={min}; right={right}");
        }
    }

    #[test]
    fn full_branch_copy_hit_and_clear_have_disjoint_targets() {
        let root=std::env::temp_dir().join(promptbox_rust::unique_id());
        std::fs::create_dir(&root).unwrap();
        let branch="hcue/20261228-0302-proof-1234567";
        let data=serde_json::json!({"codex":[{"kind":"new_spec","id":"1","repo_root":root,
            "spec_path":root.join("proof.md"),"status":"Done","fire_at":1,"attempt_at":2,
            "branch":branch,"summary":"","resume_opt_in":false}],"gemini":[],"claude":[]});
        std::fs::write(root.join("tasks-state.json"),data.to_string()).unwrap();
        let s=promptbox_rust::task::Scheduler::load(&root);
        let target=|x|panel_hit(x,206,TAB_QUOTA,&[],6,&s.pools,0,None);
        let Hit::CopyBranch(pool,index)=target(267) else {panic!("expected branch target")};
        assert_eq!(s.pools[pool][index].branch,branch);
        assert_eq!(target(390),Hit::TaskAction(0,0,false));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn running_dot_fades_then_brightens_in_1200ms() {
        let frames:Vec<_>=(0..=30).map(|n| {
            let mut s=unsafe{capsule_frame(false,CapsuleState::TaskActive,Some(n*40)).unwrap()};
            s.pixels().chunks(CAP_W as usize).nth(14).unwrap()[..40].iter().map(|p|p & 255).max().unwrap()
        }).collect();
        assert_eq!(frames[0],frames[30]);
        assert!(frames[0]>frames[15]);
        assert!(frames[..=15].windows(2).all(|pair|pair[0]>=pair[1]));
        assert!(frames[15..].windows(2).all(|pair|pair[0]<=pair[1]));
    }

    fn test_lines(t: &str) -> [String; 2] { preview_lines(t, |s| s.chars().count() <= 27) }

    #[test]
    fn footer_five_tabs_and_action_hitboxes() {
        for n in [0, 1, 3, 6] {
            let d = (0..n).collect::<Vec<_>>();
            let y = panel_height(0, n, 6) - FOOTER + 25;
            for i in 0..5 {
                let cx = TAB_X + (i as i32) * TAB_STRIDE + TAB_W / 2;
                assert_eq!(hit(cx, y, 0, &d, 6), Hit::Tab(i));
            }
            assert_eq!(hit(W - 42, 24, 0, &d, 6), Hit::Action);
            assert_eq!(hit(W - 78, 24, 0, &d, 6), Hit::None);
        }
    }

    #[test]
    fn quota_warm_toggle_hitboxes() {
        let list_top = HEADER + 10 + QUOTA_ROUTER_H;
        for i in 0..3 {
            let cy = list_top + (i as i32) * QUOTA_CARD_H + 24;
            assert_eq!(hit(WARM_BTN_X + 20, cy, TAB_QUOTA, &[], 6), Hit::WarmToggle(i));
        }
    }

    #[test]
    fn quota_menu_is_three_items_for_codex_and_one_item_for_agy() {
        let pools = Pools::default();
        // Codex pool menu: 3 items (no history)
        let y0 = HEADER + menu_y(0, &pools, 0);
        assert_eq!(panel_hit(260, y0 + 16, TAB_QUOTA, &[], 6, &pools, 0, Some(0)), Hit::Pick(0, true));
        assert_eq!(panel_hit(260, y0 + 48, TAB_QUOTA, &[], 6, &pools, 0, Some(0)), Hit::Pick(0, false));
        assert_eq!(panel_hit(260, y0 + 80, TAB_QUOTA, &[], 6, &pools, 0, Some(0)), Hit::Auto(0));
        assert_eq!(panel_hit(260, y0 + 112, TAB_QUOTA, &[], 6, &pools, 0, Some(0)), Hit::None);
        // Gemini & Claude pool menus: only 1 item ("新任务 · 选择 .md")
        for p in [1usize, 2usize] {
            let yp = HEADER + menu_y(p, &pools, 0);
            assert_eq!(panel_hit(260, yp + 16, TAB_QUOTA, &[], 6, &pools, 0, Some(p)), Hit::Pick(p, true));
            assert_eq!(panel_hit(260, yp + 48, TAB_QUOTA, &[], 6, &pools, 0, Some(p)), Hit::None);
        }
    }

    #[test]
    fn benefit_card_hitboxes() {
        for i in 0..6 {
            let cy = HEADER + BENEFIT_PAD_TOP + (i as i32) * BENEFIT_ROW + 30;
            assert_eq!(hit(120, cy, TAB_BENEFITS, &[], 6), Hit::Benefit(i));
        }
    }

    #[test]
    fn preview_keeps_two_spaced_lines() {
        let text = "中".repeat(80);
        let lines = test_lines(&text);
        assert!(!lines[0].is_empty());
        assert!(lines[1].ends_with('…'));
    }

    #[test]
    fn no_closing_punctuation_at_line_start() {
        let lines = test_lines(&("中".repeat(27) + "，后续"));
        assert!(!lines[1].starts_with('，'), "{:?}", lines);
    }

    #[test]
    fn no_opening_punctuation_at_line_end() {
        let lines = test_lines(&("中".repeat(26) + "（示例说明）"));
        assert!(!lines[0].ends_with('（'), "{:?}", lines);
    }

    #[test]
    fn multiple_punctuation_stays_with_previous_text() {
        let lines = test_lines(&("中".repeat(27) + "？！）下一行"));
        assert!(!lines[1].chars().next().is_some_and(no_start), "{:?}", lines);
    }

    #[test]
    fn ellipsis_reserves_measured_width() {
        let lines = test_lines(&"中".repeat(100));
        assert_eq!(lines[1].chars().count(), 27);
        assert!(lines[1].ends_with('…'));
    }

    #[test]
    fn capsule_supports_all_six_states() {
        for state in [
            CapsuleState::TaskActive,
            CapsuleState::Error,
            CapsuleState::Low,
            CapsuleState::Refilled,
            CapsuleState::Connected,
            CapsuleState::Off,
        ] {
            let mut s = unsafe { capsule(false, state).unwrap() };
            assert_eq!((s.w, s.h), (CAP_W, CAP_H));
            assert!(s.pixels().contains(&(0xff000000 | state.color())));
        }
    }
}

unsafe fn draw_task(s:&mut Surface,t:&Task,y:i32,p:usize,row:usize,waiting:bool,hover:Hit){
    use Status::*;
    let over=hover==Hit::TaskAction(p,row,false);
    let (bg,color,label,action)=match t.status {
        Armed=>(0x2b2f39,0x8b9cff,if waiting || t.chain && t.summary.is_empty() {"顺延待发"}else{t.label()},"取消"),
        Running=>(0x2b3146,0x8b9cff,t.label(),if t.label()==promptbox_rust::task::owner::OBSERVING {"脱离"}else{"中止"}),
        Paused=>(0x35322d,AMBER,t.label(),"×"),
        Done=>(if hover==Hit::CopyBranch(p,row){0x304248}else{0x28363b},CYAN,
               t.label(),"清除"),
        Failed=>(0x382b30,RED,t.summary.as_str(),"清除"),
    };
    s.round(22,y,392,23,5.,bg);
    s.round(29,y+9,6,6,3.,color);
    s.text(&format!("#{}",row+1),39,y,27,23,11,false,MUTED,false);
    let new=t.spec_path.is_some();
    s.round(66,y+3,41,17,3.,if new{0x2a3a44}else{0x3d382b});
    s.text(if new{"新任务"}else{"续跑"},66,y,41,23,11,false,if new{CYAN}else{AMBER},true);
    let end=if t.status==Paused{317}else{368};
    let sub=if t.status==Done && new && !t.branch.is_empty() {
        // Short timestamp in the row, full collision-safe ref on click.
        let short=t.branch.strip_prefix("hcue/").and_then(|b|b.get(4..13));
        match short {Some(s)=>format!("{label} · hcue/{s}"),None=>format!("{label} · {}",t.branch)}
    }else{label.to_owned()};
    let sw=s.measure(&sub,11,false).min(end-161)+2;
    s.text(&t.name(),113,y,end-sw-119,23,12,false,TEXT,false);
    s.text_aligned(&sub,end-sw,y,sw,23,11,false,if t.status==Armed{MUTED}else{color},DT_RIGHT);
    if t.status==Paused {
        let on=t.resume_opt_in;
        s.round(322,y+2,65,19,5.,if hover==Hit::TaskAction(p,row,true){HOVER}else if on{BTN_ON}else{BTN_IDLE});
        s.round(329,y+9,6,6,3.,if on{GREEN}else{MUTED});
        s.text(if on{"续跑开"}else{"续跑关"},336,y,48,23,12,false,if on{TEXT}else{MUTED},true);
    }
    let x=if t.status==Paused{388}else{370};
    s.text(action,x,y,414-x,23,if action=="×"{16}else{12},false,if over{TEXT}else if t.status==Running{RED}else{MUTED},true);
}
