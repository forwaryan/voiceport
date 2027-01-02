//! Native Windows surfaces mirroring the macOS quick panel, dictation status
//! overlay and result view. Drawn with GDI through the existing windows-sys
//! bindings: no extra UI toolkit, crate or runtime dependency.
use crate::actions::{Action, Actions, Stage};
use std::{
    cell::{Cell, RefCell},
    mem::size_of,
    ptr::{null, null_mut},
    sync::atomic::{AtomicI32, Ordering},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
/// Action bit ids owned by the UI layer (Action uses 1..=10, SHOW_MENU uses 8).
pub const VIEW_RESULT: u32 = 11;
pub const OPEN_PANEL: u32 = 13;
/// Posted to the hidden shell window to wake the message loop after a UI click.
pub const WAKE: u32 = WM_APP + 3;
/// WM_MOUSELEAVE lives in Win32_UI_Controls in windows-sys; keep the value local.
const WM_MOUSELEAVE_MSG: u32 = 0x02a3;
const WHITE: COLORREF = 0x00ffffff;
const INK: COLORREF = 0x001e1c1c;
const SECOND: COLORREF = 0x00736e6e;
const MUTED: COLORREF = 0x009b9696;
const ACCENT: COLORREF = 0x00ff840a;
const ACCENT_HOVER: COLORREF = 0x00eb7000;
const BTN_BG: COLORREF = 0x00f7f2f2;
const BTN_HOVER: COLORREF = 0x00eee7e7;
const BTN_BORDER: COLORREF = 0x00e4e0e0;
const DISABLED_TEXT: COLORREF = 0x00afaaaa;
const DISABLED_BG: COLORREF = 0x00faf8f8;
const DISABLED_BORDER: COLORREF = 0x00f0ecec;
const CARD_BG: COLORREF = 0x00f9f6f6;
const DIVIDER: COLORREF = 0x00f0ebeb;
const RED: COLORREF = 0x00303bff;
const ORANGE: COLORREF = 0x000095ff;
const GREEN: COLORREF = 0x0059c734;
const BAR_OFF: COLORREF = 0x00d6d0d0;
static DPI: AtomicI32 = AtomicI32::new(96);
fn s(v: i32) -> i32 {
    (v * DPI.load(Ordering::Relaxed) + 48) / 96
}
thread_local! {
    static MAIN: Cell<isize> = const { Cell::new(0) };
    static QUEUED: Cell<u32> = const { Cell::new(0) };
    static MODEL: RefCell<Model> = RefCell::new(Model::new());
    static GFX: RefCell<Option<Gfx>> = const { RefCell::new(None) };
}
/// Call once before creating any window so GDI text is crisp on scaled displays.
pub fn init() {
    unsafe {
        SetProcessDPIAware();
        let screen = GetDC(null_mut());
        if !screen.is_null() {
            let dpi = GetDeviceCaps(screen, LOGPIXELSX as i32);
            ReleaseDC(null_mut(), screen);
            if (72..=480).contains(&dpi) {
                DPI.store(dpi, Ordering::Relaxed);
            }
        }
    }
}
pub fn bind_main(hwnd: HWND) {
    MAIN.set(hwnd as isize);
    QUEUED.set(0);
}
/// UI clicks are coalesced into action bits and handed to the shell loop.
pub fn take_queued() -> u32 {
    QUEUED.replace(0)
}
fn queue(id: u32) {
    if id < 32 {
        QUEUED.set(QUEUED.get() | (1 << id));
    }
    let main = MAIN.get() as HWND;
    if !main.is_null() {
        unsafe {
            PostMessageW(main, WAKE, 0, 0);
        }
    }
}
fn rect(l: i32, t: i32, r: i32, b: i32) -> RECT {
    RECT {
        left: l,
        top: t,
        right: r,
        bottom: b,
    }
}
fn pt_in(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}
fn clamp(v: i32, lo: i32, hi: i32) -> i32 {
    if hi < lo || v < lo {
        lo
    } else if v > hi {
        hi
    } else {
        v
    }
}
fn wide0(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

// ---------------------------------------------------------------------------
// Shared state and GDI resources (thread-owned on the message-loop thread)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Button {
    Start,
    Stop,
    Cancel,
    Copy,
    View,
    Retry,
    Recover,
    Close,
}
impl Button {
    fn label(self) -> &'static str {
        match self {
            Button::Start => "开始听写",
            Button::Stop => "停止并转写",
            Button::Cancel => "取消",
            Button::Copy => "复制结果",
            Button::View => "查看全文",
            Button::Retry => "重试转写",
            Button::Recover => "恢复录音",
            Button::Close => "关闭",
        }
    }
}
struct Model {
    panel: HWND,
    overlay: HWND,
    result: HWND,
    edit: HWND,
    panel_visible: bool,
    panel_hidden_at: Option<Instant>,
    overlay_visible: bool,
    last_stage: Stage,
    settle_until: Option<Instant>,
    raw_level: u8,
    level: u8,
    level_at: Instant,
    tracking: bool,
    hover: i32,
    stage: Stage,
    can_start: bool,
    can_stop: bool,
    can_copy: bool,
    can_retry: bool,
    can_recover: bool,
    preview: String,
    hint: &'static str,
    drawn: Option<Drawn>,
}
type Drawn = (
    Stage,
    u8,
    bool,
    bool,
    bool,
    bool,
    bool,
    String,
    &'static str,
);
impl Model {
    fn new() -> Self {
        Self {
            panel: null_mut(),
            overlay: null_mut(),
            result: null_mut(),
            edit: null_mut(),
            panel_visible: false,
            panel_hidden_at: None,
            overlay_visible: false,
            last_stage: Stage::Idle,
            settle_until: None,
            raw_level: 0,
            level: 0,
            level_at: Instant::now(),
            tracking: false,
            hover: -1,
            stage: Stage::Idle,
            can_start: false,
            can_stop: false,
            can_copy: false,
            can_retry: false,
            can_recover: false,
            preview: String::new(),
            hint: "",
            drawn: None,
        }
    }
}
struct Gfx {
    title: HFONT,
    big: HFONT,
    body: HFONT,
    semi: HFONT,
    small: HFONT,
    tiny: HFONT,
    overlay: HFONT,
    reader: HFONT,
}
impl Gfx {
    fn create() -> Self {
        Self {
            title: create_font(s(16), 700),
            big: create_font(s(20), 700),
            body: create_font(s(13), 400),
            semi: create_font(s(13), 600),
            small: create_font(s(12), 400),
            tiny: create_font(s(11), 400),
            overlay: create_font(s(14), 600),
            reader: create_font(s(14), 400),
        }
    }
}
impl Drop for Gfx {
    fn drop(&mut self) {
        unsafe {
            for font in [
                self.title,
                self.big,
                self.body,
                self.semi,
                self.small,
                self.tiny,
                self.overlay,
                self.reader,
            ] {
                if !font.is_null() {
                    DeleteObject(font);
                }
            }
        }
    }
}
fn create_font(px: i32, weight: i32) -> HFONT {
    let face = wide0("Microsoft YaHei UI");
    unsafe {
        CreateFontW(
            -px,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            0,
            0,
            CLEARTYPE_QUALITY as u32,
            0,
            face.as_ptr(),
        )
    }
}
fn with_gfx<R>(f: impl FnOnce(&Gfx) -> R) -> R {
    GFX.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            *slot = Some(Gfx::create());
        }
        f(slot.as_ref().unwrap())
    })
}

// ---------------------------------------------------------------------------
// Model <-> Actions adapter
// ---------------------------------------------------------------------------

fn preview_of(text: Option<&str>) -> String {
    let Some(text) = text else {
        return String::new();
    };
    let mut out = String::new();
    let mut count = 0usize;
    let mut truncated = false;
    for ch in text.chars() {
        if ch.is_whitespace() {
            if !out.is_empty() && !out.ends_with(' ') {
                out.push(' ');
            }
            continue;
        }
        if count >= 120 {
            truncated = true;
            break;
        }
        out.push(ch);
        count += 1;
    }
    let trimmed = out.trim_end();
    if truncated {
        format!("{trimmed}…")
    } else {
        trimmed.to_string()
    }
}
fn apply(m: &mut Model, actions: &Actions) {
    m.stage = actions.stage();
    m.can_start = actions.can_start();
    m.can_stop = actions.can_stop();
    m.can_copy = actions.can_copy();
    m.can_retry = actions.can_retry();
    m.can_recover = actions.can_recover_capture();
    let preview = preview_of(actions.result_text());
    if preview != m.preview {
        m.preview = preview;
    }
    m.hint = actions.failure_hint().unwrap_or("");
}
fn panel_status(stage: Stage) -> (&'static str, COLORREF) {
    match stage {
        Stage::Idle => ("就绪", INK),
        Stage::Opening => ("正在打开麦克风", INK),
        Stage::Recording => ("正在录音", RED),
        Stage::Finishing => ("正在完成录音", INK),
        Stage::Transcribing => ("正在识别", ACCENT),
        Stage::Result => ("待复制", GREEN),
        Stage::Failed => ("识别失败", RED),
        Stage::Stopping => ("正在停止", ORANGE),
        Stage::CaptureFailed => ("录音失败", RED),
        Stage::Unavailable => ("录音不可用", MUTED),
    }
}
fn overlay_state(stage: Stage) -> Option<(&'static str, COLORREF)> {
    match stage {
        Stage::Opening => Some(("正在打开麦克风", ORANGE)),
        Stage::Recording => Some(("正在录音", RED)),
        Stage::Finishing => Some(("正在完成录音", ORANGE)),
        Stage::Transcribing => Some(("正在识别", ACCENT)),
        Stage::Stopping => Some(("正在停止", ORANGE)),
        Stage::Result => Some(("待复制", GREEN)),
        Stage::Failed => Some(("识别失败", RED)),
        Stage::CaptureFailed => Some(("录音失败", RED)),
        Stage::Idle | Stage::Unavailable => None,
    }
}

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

struct PanelLayout {
    width: i32,
    height: i32,
    buttons: Vec<(Button, RECT, bool)>,
    card: Option<RECT>,
    footer_y: i32,
}
fn hint_height(m: &Model) -> i32 {
    if m.hint.is_empty() { 0 } else { s(36) }
}
fn panel_layout(m: &Model) -> PanelLayout {
    let pad = s(20);
    let width = s(380);
    let btn_h = s(34);
    let gap = s(8);
    let mut y = s(174) + hint_height(m);
    let card = if m.preview.is_empty() {
        None
    } else {
        let r = rect(pad, y, width - pad, y + s(86));
        y += s(86) + s(14);
        Some(r)
    };
    y += s(8);
    let bw = (width - 2 * pad - 2 * gap) / 3;
    let row = |top: i32| -> [RECT; 3] {
        [
            rect(pad, top, pad + bw, top + btn_h),
            rect(pad + bw + gap, top, pad + 2 * bw + gap, top + btn_h),
            rect(
                pad + 2 * (bw + gap),
                top,
                pad + 3 * bw + 2 * gap,
                top + btn_h,
            ),
        ]
    };
    let r1 = row(y);
    y += btn_h + gap;
    let r2 = row(y);
    y += btn_h + gap;
    let mut buttons = vec![
        (Button::Start, r1[0], m.can_start),
        (Button::Stop, r1[1], m.can_stop),
        (Button::Cancel, r1[2], true),
        (Button::Copy, r2[0], m.can_copy),
        (Button::View, r2[1], m.can_copy),
        (Button::Retry, r2[2], m.can_retry),
    ];
    if m.can_recover {
        buttons.push((Button::Recover, rect(pad, y, width - pad, y + btn_h), true));
        y += btn_h + gap;
    }
    let footer_y = y + s(6);
    let height = footer_y + s(18) + s(12);
    PanelLayout {
        width,
        height,
        buttons,
        card,
        footer_y,
    }
}
fn result_layout(w: i32, h: i32) -> (RECT, RECT, RECT) {
    let margin = s(16);
    let footer = s(56);
    let btn_h = s(34);
    let edit = rect(margin, margin, w - margin, (h - footer).max(margin + s(80)));
    let y = h - s(14) - btn_h;
    let close = rect(w - margin - s(96), y, w - margin, y + btn_h);
    let copy = rect(close.left - s(8) - s(112), y, close.left - s(8), y + btn_h);
    (edit, copy, close)
}
fn panel_position(w: i32, h: i32) -> (i32, i32) {
    unsafe {
        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = size_of::<MONITORINFO>() as u32;
        let (l, t, r, b) = if !mon.is_null() && GetMonitorInfoW(mon, &mut mi) != 0 {
            (
                mi.rcWork.left,
                mi.rcWork.top,
                mi.rcWork.right,
                mi.rcWork.bottom,
            )
        } else {
            (
                0,
                0,
                GetSystemMetrics(SM_CXSCREEN),
                GetSystemMetrics(SM_CYSCREEN),
            )
        };
        (
            clamp(pt.x - w / 2, l + s(8), r - w - s(8)),
            clamp(pt.y - h - s(20), t + s(8), b - h - s(8)),
        )
    }
}
unsafe fn position_overlay(hwnd: HWND) {
    if hwnd.is_null() {
        return;
    }
    unsafe {
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = size_of::<MONITORINFO>() as u32;
        let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let (left, top, wide) = if !mon.is_null() && GetMonitorInfoW(mon, &mut mi) != 0 {
            (
                mi.rcWork.left,
                mi.rcWork.top,
                mi.rcWork.right - mi.rcWork.left,
            )
        } else {
            (0, 0, GetSystemMetrics(SM_CXSCREEN))
        };
        let ow = s(232);
        let x = left + ((wide - ow) / 2).max(0);
        let y = top + s(12);
        SetWindowPos(hwnd, HWND_TOPMOST, x, y, ow, s(44), SWP_NOACTIVATE);
    }
}

// ---------------------------------------------------------------------------
// Painting
// ---------------------------------------------------------------------------

unsafe fn fill_rect(hdc: HDC, r: RECT, color: COLORREF) {
    unsafe {
        let brush = CreateSolidBrush(color);
        if !brush.is_null() {
            FillRect(hdc, &r, brush);
            DeleteObject(brush);
        }
    }
}
unsafe fn round_fill(hdc: HDC, r: RECT, radius: i32, color: COLORREF) {
    unsafe {
        let brush = CreateSolidBrush(color);
        if brush.is_null() {
            return;
        }
        let old_pen = SelectObject(hdc, GetStockObject(NULL_PEN));
        let old_brush = SelectObject(hdc, brush);
        RoundRect(hdc, r.left, r.top, r.right, r.bottom, radius, radius);
        SelectObject(hdc, old_brush);
        SelectObject(hdc, old_pen);
        DeleteObject(brush);
    }
}
unsafe fn round_outline(hdc: HDC, r: RECT, radius: i32, color: COLORREF) {
    unsafe {
        let pen = CreatePen(PS_INSIDEFRAME, 1, color);
        if pen.is_null() {
            return;
        }
        let old_pen = SelectObject(hdc, pen);
        let old_brush = SelectObject(hdc, GetStockObject(NULL_BRUSH));
        RoundRect(hdc, r.left, r.top, r.right, r.bottom, radius, radius);
        SelectObject(hdc, old_brush);
        SelectObject(hdc, old_pen);
        DeleteObject(pen);
    }
}
unsafe fn text(hdc: HDC, t: &str, mut r: RECT, font: HFONT, color: COLORREF, fmt: u32) -> RECT {
    if t.is_empty() || font.is_null() {
        return r;
    }
    unsafe {
        let w: Vec<u16> = t.encode_utf16().collect();
        let old = SelectObject(hdc, font);
        SetBkMode(hdc, TRANSPARENT as i32);
        SetTextColor(hdc, color);
        DrawTextW(hdc, w.as_ptr(), w.len() as i32, &mut r, fmt);
        SelectObject(hdc, old);
        r
    }
}
fn button_colors(btn: Button, enabled: bool, hover: bool) -> (COLORREF, COLORREF, COLORREF) {
    if !enabled {
        (DISABLED_BG, DISABLED_TEXT, DISABLED_BORDER)
    } else if matches!(btn, Button::Start) {
        let bg = if hover { ACCENT_HOVER } else { ACCENT };
        (bg, WHITE, bg)
    } else {
        let bg = if hover { BTN_HOVER } else { BTN_BG };
        (bg, INK, BTN_BORDER)
    }
}
unsafe fn paint_panel(hdc: HDC, m: &Model) {
    with_gfx(|g| unsafe {
        let mut rc = rect(0, 0, 0, 0);
        GetClientRect(m.panel, &mut rc);
        let (w, h) = (rc.right, rc.bottom);
        fill_rect(hdc, rect(0, 0, w, h), WHITE);
        let layout = panel_layout(m);
        let pad = s(20);

        // Blue circular waveform logo.
        let lx = pad;
        let ly = s(15);
        let ls = s(26);
        let brand = CreateSolidBrush(ACCENT);
        if !brand.is_null() {
            let old_pen = SelectObject(hdc, GetStockObject(NULL_PEN));
            let old_brush = SelectObject(hdc, brand);
            Ellipse(hdc, lx, ly, lx + ls, ly + ls);
            SelectObject(hdc, old_brush);
            SelectObject(hdc, old_pen);
            DeleteObject(brand);
        }
        let mark = CreateSolidBrush(WHITE);
        if !mark.is_null() {
            let cx = lx + ls / 2;
            let cy = ly + ls / 2;
            let bw = s(2);
            let bgap = s(2);
            let start = cx - (3 * bw + 2 * bgap) / 2;
            for (i, bh) in [s(6), s(14), s(8)].into_iter().enumerate() {
                let bx = start + i as i32 * (bw + bgap);
                let bar = rect(bx, cy - bh / 2, bx + bw, cy - bh / 2 + bh);
                FillRect(hdc, &bar, mark);
            }
            DeleteObject(mark);
        }
        text(
            hdc,
            "VoicePort",
            rect(lx + ls + s(10), s(12), w - pad, s(44)),
            g.title,
            INK,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE,
        );

        fill_rect(hdc, rect(pad, s(56), w - pad, s(57)), DIVIDER);

        // Source + language row.
        text(
            hdc,
            "当前来源",
            rect(pad, s(66), w - pad, s(84)),
            g.small,
            SECOND,
            DT_LEFT | DT_SINGLELINE | DT_VCENTER,
        );
        text(
            hdc,
            "识别语言：自动检测",
            rect(pad, s(66), w - pad, s(84)),
            g.small,
            SECOND,
            DT_RIGHT | DT_SINGLELINE | DT_VCENTER,
        );
        text(
            hdc,
            "ChatGPT 云端",
            rect(pad, s(86), w - pad, s(116)),
            g.big,
            INK,
            DT_LEFT | DT_SINGLELINE | DT_VCENTER,
        );

        // Status line: prefix + colored value.
        let prefix = text(
            hdc,
            "听写状态：",
            rect(0, 0, 0, 0),
            g.body,
            SECOND,
            DT_SINGLELINE | DT_CALCRECT,
        );
        let sx = pad + (prefix.right - prefix.left);
        text(
            hdc,
            "听写状态：",
            rect(pad, s(120), w - pad, s(142)),
            g.body,
            SECOND,
            DT_LEFT | DT_SINGLELINE | DT_VCENTER,
        );
        let (status, color) = panel_status(m.stage);
        text(
            hdc,
            status,
            rect(sx, s(120), w - pad, s(142)),
            g.semi,
            color,
            DT_LEFT | DT_SINGLELINE | DT_VCENTER,
        );
        text(
            hdc,
            "快捷键：Ctrl + Alt + 空格 · 开始 / 停止听写",
            rect(pad, s(146), w - pad, s(164)),
            g.small,
            SECOND,
            DT_LEFT | DT_SINGLELINE | DT_VCENTER,
        );
        // Actionable failure hint (auth, network, retry), wrapped in place.
        let hint_h = hint_height(m);
        if hint_h > 0 {
            text(
                hdc,
                m.hint,
                rect(pad, s(166), w - pad, s(166) + hint_h - s(4)),
                g.small,
                RED,
                DT_LEFT | DT_TOP | DT_WORDBREAK | DT_NOPREFIX,
            );
        }

        // Latest result card.
        if let Some(card) = layout.card {
            round_fill(hdc, card, s(10), CARD_BG);
            text(
                hdc,
                "转写结果",
                rect(
                    card.left + s(10),
                    card.top + s(5),
                    card.right - s(10),
                    card.top + s(20),
                ),
                g.tiny,
                MUTED,
                DT_LEFT | DT_SINGLELINE | DT_VCENTER,
            );
            text(
                hdc,
                &m.preview,
                rect(
                    card.left + s(10),
                    card.top + s(21),
                    card.right - s(10),
                    card.bottom - s(6),
                ),
                g.small,
                INK,
                DT_LEFT | DT_TOP | DT_WORDBREAK | DT_WORD_ELLIPSIS | DT_NOPREFIX,
            );
        }

        // Buttons.
        for (i, (btn, r, enabled)) in layout.buttons.iter().enumerate() {
            let hover = *enabled && m.hover == i as i32;
            let (bg, fg, border) = button_colors(*btn, *enabled, hover);
            round_fill(hdc, *r, s(8), bg);
            round_outline(hdc, *r, s(8), border);
            text(
                hdc,
                btn.label(),
                *r,
                g.semi,
                fg,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
        }

        text(
            hdc,
            "点击面板外部或按 Esc 收起",
            rect(pad, layout.footer_y, w - pad, layout.footer_y + s(18)),
            g.tiny,
            MUTED,
            DT_CENTER | DT_SINGLELINE | DT_VCENTER,
        );
    });
}
unsafe fn paint_overlay(hdc: HDC, m: &Model) {
    with_gfx(|g| unsafe {
        let w = s(232);
        let h = s(44);
        fill_rect(hdc, rect(0, 0, w, h), WHITE);
        let Some((label, dot)) = overlay_state(m.stage) else {
            return;
        };
        let d = s(9);
        let dx = s(18);
        let dy = (h - d) / 2;
        let brush = CreateSolidBrush(dot);
        if !brush.is_null() {
            let old_pen = SelectObject(hdc, GetStockObject(NULL_PEN));
            let old_brush = SelectObject(hdc, brush);
            Ellipse(hdc, dx, dy, dx + d, dy + d);
            SelectObject(hdc, old_brush);
            SelectObject(hdc, old_pen);
            DeleteObject(brush);
        }
        text(
            hdc,
            label,
            rect(dx + d + s(10), 0, w - s(54), h),
            g.overlay,
            INK,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE,
        );
        let bw = s(3);
        let gap = s(3);
        let base_x = w - s(18) - (4 * bw + 3 * gap);
        let level = if m.stage == Stage::Recording {
            m.level
        } else {
            0
        };
        for (i, full) in [s(8), s(14), s(20), s(15)].into_iter().enumerate() {
            let active = (i as u8) < level;
            let bh = if active { full } else { s(4) };
            let x = base_x + i as i32 * (bw + gap);
            let y = (h - bh) / 2;
            round_fill(
                hdc,
                rect(x, y, x + bw, y + bh),
                bw / 2,
                if active { dot } else { BAR_OFF },
            );
        }
    });
}
unsafe fn paint_result(hdc: HDC, m: &Model) {
    with_gfx(|g| unsafe {
        let mut rc = rect(0, 0, 0, 0);
        GetClientRect(m.result, &mut rc);
        let (w, h) = (rc.right, rc.bottom);
        fill_rect(hdc, rect(0, 0, w, h), WHITE);
        let (_, copy, close) = result_layout(w, h);
        for (btn, r, enabled, primary) in [
            (Button::Copy, copy, m.can_copy, true),
            (Button::Close, close, true, false),
        ] {
            let (bg, fg, border) = if !enabled {
                (DISABLED_BG, DISABLED_TEXT, DISABLED_BORDER)
            } else if primary {
                (ACCENT, WHITE, ACCENT)
            } else {
                (BTN_BG, INK, BTN_BORDER)
            };
            round_fill(hdc, r, s(8), bg);
            round_outline(hdc, r, s(8), border);
            text(
                hdc,
                btn.label(),
                r,
                g.semi,
                fg,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
        }
        text(
            hdc,
            "可在上方选中文本后按 Ctrl+C 复制",
            rect(s(16), copy.top, copy.left - s(8), copy.bottom),
            g.small,
            MUTED,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE,
        );
    });
}
unsafe fn paint_panel_window(hwnd: HWND) {
    unsafe {
        let mut ps: PAINTSTRUCT = std::mem::zeroed();
        let hdc = BeginPaint(hwnd, &mut ps);
        if !hdc.is_null() {
            MODEL.with(|cell| {
                let m = cell.borrow();
                paint_panel(hdc, &m);
            });
            EndPaint(hwnd, &ps);
        }
    }
}
unsafe fn paint_overlay_window(hwnd: HWND) {
    unsafe {
        let mut ps: PAINTSTRUCT = std::mem::zeroed();
        let hdc = BeginPaint(hwnd, &mut ps);
        if !hdc.is_null() {
            MODEL.with(|cell| {
                let m = cell.borrow();
                paint_overlay(hdc, &m);
            });
            EndPaint(hwnd, &ps);
        }
    }
}
unsafe fn paint_result_window(hwnd: HWND) {
    unsafe {
        let mut ps: PAINTSTRUCT = std::mem::zeroed();
        let hdc = BeginPaint(hwnd, &mut ps);
        if !hdc.is_null() {
            MODEL.with(|cell| {
                let m = cell.borrow();
                paint_result(hdc, &m);
            });
            EndPaint(hwnd, &ps);
        }
    }
}

// ---------------------------------------------------------------------------
// Public entry points called from the shell message loop
// ---------------------------------------------------------------------------

fn hide_panel(m: &mut Model, now: Instant) {
    if !m.panel_visible && m.panel.is_null() {
        return;
    }
    unsafe {
        if !m.panel.is_null() {
            ShowWindow(m.panel, SW_HIDE);
        }
    }
    m.panel_visible = false;
    m.hover = -1;
    m.tracking = false;
    m.panel_hidden_at = Some(now);
}
fn press_panel(btn: Button) {
    match btn {
        Button::Start => queue(Action::Start as u32),
        Button::Stop => queue(Action::Stop as u32),
        Button::Cancel => queue(Action::Cancel as u32),
        Button::Copy => queue(Action::Copy as u32),
        Button::View => queue(VIEW_RESULT),
        Button::Retry => queue(Action::Retry as u32),
        Button::Recover => queue(Action::RecoverCapture as u32),
        Button::Close => {}
    }
}
pub fn toggle_panel(actions: &Actions) {
    let now = Instant::now();
    MODEL.with(|cell| {
        let mut m = cell.borrow_mut();
        if m.panel_visible {
            hide_panel(&mut m, now);
            return;
        }
        if let Some(hidden) = m.panel_hidden_at.take() {
            if now.duration_since(hidden) < Duration::from_millis(450) {
                return;
            }
        }
        if m.panel.is_null() {
            return;
        }
        apply(&mut m, actions);
        let layout = panel_layout(&m);
        let (x, y) = panel_position(layout.width, layout.height);
        unsafe {
            let rgn = CreateRoundRectRgn(0, 0, layout.width + 1, layout.height + 1, s(14), s(14));
            if !rgn.is_null() && SetWindowRgn(m.panel, rgn, 0) == 0 {
                DeleteObject(rgn);
            }
            MoveWindow(m.panel, x, y, layout.width, layout.height, 0);
            ShowWindow(m.panel, SW_SHOW);
            SetForegroundWindow(m.panel);
            InvalidateRect(m.panel, null(), 0);
        }
        m.panel_visible = true;
        m.hover = -1;
        m.tracking = false;
    });
}
pub fn show_result(text: &str) {
    MODEL.with(|cell| {
        let m = cell.borrow();
        if m.result.is_null() || m.edit.is_null() {
            return;
        }
        unsafe {
            // Edit controls need CRLF to break lines; results use bare LF.
            let normalized = text.replace("\r\n", "\n").replace('\n', "\r\n");
            let data = wide0(&normalized);
            SendMessageW(m.edit, WM_SETTEXT, 0, data.as_ptr() as LPARAM);
            SendMessageW(m.edit, 0x00b1, 0, 0); // EM_SETSEL: caret at start
            ShowWindow(m.result, SW_SHOW);
            // A hidden STARTUPINFO (background launcher) makes the process's
            // first ShowWindow obey SW_HIDE; retry explicitly if still hidden.
            if IsWindowVisible(m.result) == 0 {
                ShowWindow(m.result, SW_SHOW);
            }
            SetForegroundWindow(m.result);
            InvalidateRect(m.result, null(), 0);
        }
    });
}
/// Refresh panel/overlay from action state. Cheap; called each loop tick.
pub fn sync(actions: &Actions) {
    let stage = actions.stage();
    let now = Instant::now();
    MODEL.with(|cell| {
        let mut m = cell.borrow_mut();
        apply(&mut m, actions);

        let raw = crate::capture::level();
        if raw != m.raw_level {
            m.raw_level = raw;
            m.level = raw;
            m.level_at = now;
        } else if m.level > 0 && now.duration_since(m.level_at) > Duration::from_millis(320) {
            m.level = m.level.saturating_sub(1);
            m.level_at = now;
        }

        let live = matches!(
            stage,
            Stage::Opening
                | Stage::Recording
                | Stage::Finishing
                | Stage::Transcribing
                | Stage::Stopping
        );
        let settle = matches!(stage, Stage::Result | Stage::Failed | Stage::CaptureFailed);
        let show = if live {
            m.settle_until = None;
            true
        } else if settle {
            if m.last_stage != stage {
                m.settle_until = Some(now + Duration::from_millis(2200));
            }
            m.settle_until.is_some_and(|until| now < until)
        } else {
            m.settle_until = None;
            false
        };
        if m.last_stage != stage {
            m.last_stage = stage;
        }
        // Repaint only when something visible changed. Unconditional
        // InvalidateRect from sync would keep WM_PAINT pending forever, and
        // WM_PAINT has priority over WM_TIMER, starving the poll tick.
        let sig: Drawn = (
            stage,
            m.level,
            m.can_start,
            m.can_stop,
            m.can_copy,
            m.can_retry,
            m.can_recover,
            m.preview.clone(),
            m.hint,
        );
        let changed = m.drawn.as_ref() != Some(&sig);
        let toggled = show != m.overlay_visible;
        m.drawn = Some(sig);
        if !m.overlay.is_null() {
            unsafe {
                if toggled {
                    m.overlay_visible = show;
                    if show {
                        position_overlay(m.overlay);
                        ShowWindow(m.overlay, SW_SHOWNOACTIVATE);
                    } else {
                        ShowWindow(m.overlay, SW_HIDE);
                    }
                }
                if show && (changed || toggled) {
                    InvalidateRect(m.overlay, null(), 0);
                }
                if m.panel_visible && changed {
                    InvalidateRect(m.panel, null(), 0);
                }
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Window procedures
// ---------------------------------------------------------------------------

fn mouse_xy(l: LPARAM) -> (i32, i32) {
    (
        (l & 0xffff) as i16 as i32,
        ((l >> 16) & 0xffff) as i16 as i32,
    )
}
unsafe extern "system" fn panel_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let guarded = std::panic::catch_unwind(|| match msg {
        WM_PAINT => {
            unsafe { paint_panel_window(hwnd) };
            0
        }
        WM_ERASEBKGND => 1,
        WM_LBUTTONUP => {
            let (x, y) = mouse_xy(l);
            let hit = MODEL.with(|cell| {
                let m = cell.borrow();
                let layout = panel_layout(&m);
                layout
                    .buttons
                    .iter()
                    .find(|(_, r, enabled)| *enabled && pt_in(r, x, y))
                    .map(|(btn, _, _)| *btn)
            });
            if let Some(btn) = hit {
                press_panel(btn);
            }
            0
        }
        WM_MOUSEMOVE => {
            let (x, y) = mouse_xy(l);
            let (changed, tracking) = MODEL.with(|cell| {
                let mut m = cell.borrow_mut();
                let layout = panel_layout(&m);
                let hover = layout
                    .buttons
                    .iter()
                    .position(|(_, r, enabled)| *enabled && pt_in(r, x, y))
                    .map_or(-1, |i| i as i32);
                let changed = hover != m.hover;
                m.hover = hover;
                (changed, m.tracking)
            });
            if changed {
                unsafe { InvalidateRect(hwnd, null(), 0) };
            }
            if !tracking {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                if unsafe { TrackMouseEvent(&mut tme) } != 0 {
                    MODEL.with(|cell| cell.borrow_mut().tracking = true);
                }
            }
            0
        }
        WM_MOUSELEAVE_MSG => {
            let mut changed = false;
            MODEL.with(|cell| {
                let mut m = cell.borrow_mut();
                m.tracking = false;
                if m.hover != -1 {
                    m.hover = -1;
                    changed = true;
                }
            });
            if changed {
                unsafe { InvalidateRect(hwnd, null(), 0) };
            }
            0
        }
        WM_KEYDOWN if w as u16 == VK_ESCAPE => {
            let now = Instant::now();
            MODEL.with(|cell| {
                let mut m = cell.borrow_mut();
                if m.panel_visible {
                    hide_panel(&mut m, now);
                }
            });
            0
        }
        WM_ACTIVATE => {
            if (w & 0xffff) as u32 == WA_INACTIVE {
                let now = Instant::now();
                MODEL.with(|cell| {
                    let mut m = cell.borrow_mut();
                    if m.panel_visible {
                        hide_panel(&mut m, now);
                    }
                });
            }
            0
        }
        WM_CLOSE => {
            let now = Instant::now();
            MODEL.with(|cell| {
                let mut m = cell.borrow_mut();
                if m.panel_visible {
                    hide_panel(&mut m, now);
                }
            });
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, w, l) },
    });
    match guarded {
        Ok(v) => v,
        Err(_) => {
            unsafe { PostQuitMessage(1) };
            0
        }
    }
}
unsafe extern "system" fn overlay_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let guarded = std::panic::catch_unwind(|| match msg {
        WM_PAINT => {
            unsafe { paint_overlay_window(hwnd) };
            0
        }
        WM_ERASEBKGND => 1,
        WM_NCHITTEST => HTTRANSPARENT as LRESULT,
        WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
        _ => unsafe { DefWindowProcW(hwnd, msg, w, l) },
    });
    match guarded {
        Ok(v) => v,
        Err(_) => {
            unsafe { PostQuitMessage(1) };
            0
        }
    }
}
unsafe extern "system" fn result_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let guarded = std::panic::catch_unwind(|| match msg {
        WM_PAINT => {
            unsafe { paint_result_window(hwnd) };
            0
        }
        WM_ERASEBKGND => 1,
        WM_SIZE => {
            let mut rc = rect(0, 0, 0, 0);
            unsafe { GetClientRect(hwnd, &mut rc) };
            let (edit, _, _) = result_layout(rc.right, rc.bottom);
            MODEL.with(|cell| {
                let m = cell.borrow();
                if !m.edit.is_null() {
                    unsafe {
                        MoveWindow(
                            m.edit,
                            edit.left,
                            edit.top,
                            edit.right - edit.left,
                            edit.bottom - edit.top,
                            1,
                        );
                    }
                }
            });
            unsafe { InvalidateRect(hwnd, null(), 0) };
            0
        }
        WM_LBUTTONUP => {
            let (x, y) = mouse_xy(l);
            let mut rc = rect(0, 0, 0, 0);
            unsafe { GetClientRect(hwnd, &mut rc) };
            let (_, copy, close) = result_layout(rc.right, rc.bottom);
            if pt_in(&copy, x, y) {
                if MODEL.with(|cell| cell.borrow().can_copy) {
                    queue(Action::Copy as u32);
                }
            } else if pt_in(&close, x, y) {
                unsafe { ShowWindow(hwnd, SW_HIDE) };
            }
            0
        }
        WM_CLOSE => {
            unsafe { ShowWindow(hwnd, SW_HIDE) };
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, w, l) },
    });
    match guarded {
        Ok(v) => v,
        Err(_) => {
            unsafe { PostQuitMessage(1) };
            0
        }
    }
}

// ---------------------------------------------------------------------------
// Lifecycle
// ---------------------------------------------------------------------------

pub struct Ui {
    instance: HINSTANCE,
    panel: HWND,
    overlay: HWND,
    result: HWND,
    classes: [Vec<u16>; 3],
    registered: usize,
}
unsafe fn register_class(
    class: &[u16],
    proc_: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
    instance: HINSTANCE,
    arrow: HCURSOR,
) -> bool {
    unsafe {
        let def = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(proc_),
            hInstance: instance,
            hCursor: arrow,
            lpszClassName: class.as_ptr(),
            ..std::mem::zeroed()
        };
        RegisterClassExW(&def) != 0
    }
}
impl Ui {
    pub fn new(instance: HINSTANCE) -> Result<Ui, String> {
        unsafe {
            let arrow = LoadCursorW(null_mut(), IDC_ARROW);
            let mut ui = Ui {
                instance,
                panel: null_mut(),
                overlay: null_mut(),
                result: null_mut(),
                classes: [
                    wide0("VoicePort.QuickPanel"),
                    wide0("VoicePort.Overlay"),
                    wide0("VoicePort.Result"),
                ],
                registered: 0,
            };
            for (i, proc_) in [
                panel_proc as unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
                overlay_proc,
                result_proc,
            ]
            .into_iter()
            .enumerate()
            {
                if !register_class(&ui.classes[i], proc_, instance, arrow) {
                    return Err("Native panel unavailable".into());
                }
                ui.registered += 1;
            }

            ui.panel = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                ui.classes[0].as_ptr(),
                wide0("VoicePort").as_ptr(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                instance,
                null(),
            );
            if ui.panel.is_null() {
                return Err("Native panel unavailable".into());
            }

            let ow = s(232);
            let oh = s(44);
            ui.overlay = CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_NOACTIVATE
                    | WS_EX_TOOLWINDOW
                    | WS_EX_TOPMOST,
                ui.classes[1].as_ptr(),
                wide0("VoicePort 听写状态").as_ptr(),
                WS_POPUP,
                0,
                0,
                ow,
                oh,
                null_mut(),
                null_mut(),
                instance,
                null(),
            );
            if ui.overlay.is_null() {
                return Err("Native overlay unavailable".into());
            }
            SetLayeredWindowAttributes(ui.overlay, 0, 255, LWA_ALPHA);
            let rgn = CreateRoundRectRgn(0, 0, ow + 1, oh + 1, oh, oh);
            if !rgn.is_null() && SetWindowRgn(ui.overlay, rgn, 0) == 0 {
                DeleteObject(rgn);
            }
            position_overlay(ui.overlay);

            ui.result = CreateWindowExW(
                0,
                ui.classes[2].as_ptr(),
                wide0("听写结果 - VoicePort").as_ptr(),
                WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_THICKFRAME | WS_CLIPCHILDREN,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                s(640),
                s(520),
                null_mut(),
                null_mut(),
                instance,
                null(),
            );
            if ui.result.is_null() {
                return Err("Native result window unavailable".into());
            }
            let edit = CreateWindowExW(
                WS_EX_CLIENTEDGE,
                wide0("EDIT").as_ptr(),
                wide0("").as_ptr(),
                WS_CHILD
                    | WS_VISIBLE
                    | WS_VSCROLL
                    | (ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL | ES_WANTRETURN | ES_NOHIDESEL)
                        as u32,
                0,
                0,
                0,
                0,
                ui.result,
                null_mut(),
                instance,
                null(),
            );
            if edit.is_null() {
                return Err("Native result view unavailable".into());
            }
            with_gfx(|g| {
                SendMessageW(edit, WM_SETFONT, g.reader as WPARAM, 1);
            });
            MODEL.with(|cell| {
                let mut m = cell.borrow_mut();
                m.panel = ui.panel;
                m.overlay = ui.overlay;
                m.result = ui.result;
                m.edit = edit;
            });
            SendMessageW(ui.result, WM_SIZE, 0, 0);
            Ok(ui)
        }
    }
}
impl Drop for Ui {
    fn drop(&mut self) {
        MODEL.with(|cell| {
            let mut m = cell.borrow_mut();
            m.panel = null_mut();
            m.overlay = null_mut();
            m.result = null_mut();
            m.edit = null_mut();
            m.panel_visible = false;
            m.overlay_visible = false;
        });
        unsafe {
            if !self.result.is_null() {
                DestroyWindow(self.result);
            }
            if !self.overlay.is_null() {
                DestroyWindow(self.overlay);
            }
            if !self.panel.is_null() {
                DestroyWindow(self.panel);
            }
            for class in self.classes.iter().take(self.registered) {
                UnregisterClassW(class.as_ptr(), self.instance);
            }
        }
        GFX.with(|cell| {
            cell.borrow_mut().take();
        });
    }
}
