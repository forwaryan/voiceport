//! The interactive view and export share a renderer that accepts aggregates only.
use super::*;
use crate::controller::recent_dictations::overview::{Overview, OverviewTask};
use objc2::{AnyThread, Message};
use objc2_foundation::{NSData, NSDictionary};
use std::io::Write;

const WIDTH: f64 = 536.;
const HEIGHT: f64 = 356.;
const STEP: f64 = 16.;
const LEFT: f64 = 38.;
const TOP: f64 = 170.;

struct State {
    summary: Box<Overview>,
    selected: Cell<usize>,
}

define_class!(
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    #[ivars = State]
    struct Review;

    impl Review {
        #[unsafe(method(drawRect:))]
        fn draw(&self, _dirty: NSRect) {
            render(&self.ivars().summary, Some(self.ivars().selected.get()));
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool { true }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            let point = self.convertPoint_fromView(event.locationInWindow(), None);
            let x = (point.x - LEFT) / STEP;
            let y = (HEIGHT - point.y - TOP) / STEP;
            if x >= 0. && (0. ..7.).contains(&y) {
                let slot = x as usize * 7 + y as usize;
                if let Some(index) = slot.checked_sub(self.ivars().summary.days[0].weekday) {
                    self.select(index);
                }
            }
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            if let Some(window) = self.window() { window.makeFirstResponder(Some(self)); }
            self.mouse_moved(sel!(mouseMoved:), event);
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            let delta = match event.keyCode() {
                123 => -7, 124 => 7, 125 => 1, 126 => -1,
                _ => return unsafe { msg_send![super(self), keyDown: event] },
            };
            self.select(self.ivars().selected.get().saturating_add_signed(delta));
        }
    }
);

impl Review {
    fn build(mtm: MainThreadMarker, summary: Overview) -> Retained<Self> {
        let last = summary.days.len() - 1;
        let view = Self::alloc(mtm).set_ivars(State {
            summary: Box::new(summary),
            selected: Cell::new(last),
        });
        let view: Retained<Self> =
            unsafe { msg_send![super(view), initWithFrame: rect(0.,0., WIDTH, HEIGHT)] };
        let area = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(
                NSTrackingArea::alloc(),
                view.bounds(),
                NSTrackingAreaOptions::MouseMoved | NSTrackingAreaOptions::ActiveInKeyWindow,
                Some(&view),
                None,
            )
        };
        view.addTrackingArea(&area);
        view.setAccessibilityElement(true);
        view.setAccessibilityRole(Some(unsafe { NSAccessibilityGroupRole }));
        view.setAccessibilityLabel(Some(&NSString::from_str(
            &metrics(&view.ivars().summary).join("，"),
        )));
        view.setAccessibilityHelp(Some(ns_string!(
            "方向键查看每日字数，左右切换周，上下切换天"
        )));
        view.select(last);
        view
    }

    fn select(&self, index: usize) {
        if let Some(day) = self.ivars().summary.days.get(index) {
            self.ivars().selected.set(index);
            self.setAccessibilityValueDescription(Some(&NSString::from_str(&day_label(day))));
            self.setNeedsDisplay(true);
        }
    }
}

fn day_label(day: &crate::controller::recent_dictations::overview::Day) -> String {
    let missing = if day.missing_text > 0 {
        format!(" · {} 条缺正文", day.missing_text)
    } else {
        String::new()
    };
    format!("{}   {} 字{missing}", day.date, day.characters)
}

fn duration(ms: Option<u64>) -> String {
    let Some(ms) = ms else {
        return "暂无数据".into();
    };
    let seconds = ms / 1000;
    match seconds {
        0 if ms > 0 => "< 1 秒".into(),
        0..60 => format!("{seconds} 秒"),
        60..3600 => format!("{} 分 {} 秒", seconds / 60, seconds % 60),
        _ => format!("{} 小时 {} 分", seconds / 3600, seconds / 60 % 60),
    }
}

fn metrics(s: &Overview) -> [String; 4] {
    [
        format!("{} 字", s.characters),
        duration(s.saved_ms),
        s.speed_per_minute
            .map_or("暂无数据".into(), |speed| format!("{speed:.0} 字/分钟")),
        duration(s.recording_ms),
    ]
}

fn text(x: f64, top: f64, value: &str, size: f64, bold: bool) {
    let font = if bold {
        NSFont::systemFontOfSize_weight(size, unsafe { NSFontWeightSemibold })
    } else {
        NSFont::systemFontOfSize(size)
    };
    let color = if bold {
        NSColor::labelColor()
    } else {
        NSColor::secondaryLabelColor()
    };
    let attrs = unsafe {
        NSDictionary::<NSString, AnyObject>::from_slices(
            &[NSFontAttributeName, NSForegroundColorAttributeName],
            &[&*font, &*color],
        )
    };
    let string = NSString::from_str(value);
    let height = unsafe { string.sizeWithAttributes(Some(&attrs)) }.height;
    unsafe {
        string.drawAtPoint_withAttributes(NSPoint::new(x, HEIGHT - top - height), Some(&attrs))
    };
}

fn box_at(x: f64, top: f64, w: f64, h: f64, corner: f64, fill: &NSColor) -> Retained<NSBezierPath> {
    let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
        rect(x, HEIGHT - top - h, w, h),
        corner,
        corner,
    );
    fill.setFill();
    path.fill();
    path
}

fn render(s: &Overview, selected: Option<usize>) {
    NSColor::windowBackgroundColor().setFill();
    NSBezierPath::fillRect(rect(0., 0., WIDTH, HEIGHT));
    text(14., 10., "VoicePort  ·  听写回顾", 16., true);
    text(
        320.,
        13.,
        &format!(
            "本机历史  ·  {} 条  ·  {} 条缺正文",
            s.entries, s.missing_text
        ),
        11.,
        false,
    );
    let labels = ["累计听写字数", "估算节省时间", "平均口述语速", "总口述时长"];
    for (i, value) in metrics(s).iter().enumerate() {
        let x = 14. + (i % 2) as f64 * 258.;
        let y = 38. + (i / 2) as f64 * 52.;
        box_at(x, y, 250., 46., 8., &material::group_fill());
        text(x + 12., y + 6., value, 17., true);
        text(x + 12., y + 27., labels[i], 11., false);
    }
    let peak = s
        .days
        .iter()
        .map(|d| d.characters)
        .max()
        .unwrap_or_default();
    let ramp = [
        material::group_fill(),
        material::adaptive_color([184, 224, 220], [30, 79, 79], 1.),
        material::adaptive_color([111, 192, 184], [37, 125, 122], 1.),
        material::adaptive_color([43, 151, 144], [67, 175, 165], 1.),
        material::adaptive_color([0, 103, 99], [137, 224, 210], 1.),
    ];
    text(14., 148., "近 140 天  ·  本机日期", 12., true);
    text(214., 148., "0 字", 11., false);
    for (i, color) in ramp.iter().enumerate() {
        box_at(240. + i as f64 * 14., 150., 11., 11., 3., color);
    }
    text(314., 148., &format!("{peak} 字"), 11., false);
    for (row, label) in ["一", "二", "三", "四", "五", "六", "日"]
        .iter()
        .enumerate()
    {
        text(16., TOP + row as f64 * STEP, label, 10., false);
    }
    for (i, day) in s.days.iter().enumerate() {
        let slot = i + s.days[0].weekday;
        let x = LEFT + (slot / 7) as f64 * STEP;
        let y = TOP + (slot % 7) as f64 * STEP;
        let level = if day.characters == 0 {
            0
        } else {
            (day.characters as f64 * 4. / peak as f64).ceil() as usize
        };
        let path = box_at(x + 1., y + 1., 13., 13., 3., &ramp[level]);
        if selected == Some(i) || day.missing_text > 0 {
            NSColor::labelColor().setStroke();
            path.setLineWidth(if selected == Some(i) { 2. } else { 0.7 });
            path.stroke();
        }
        if day.date.ends_with("-01") && slot >= 7 {
            text(x, 284., &format!("{}月", &day.date[5..7]), 10., false);
        }
    }
    let detail = selected
        .map(|i| day_label(&s.days[i]))
        .unwrap_or_else(|| format!("{} 至 {}", s.days[0].date, s.days.last().unwrap().date));
    text(14., 301., &detail, 12., true);
    if selected.is_some() {
        text(225., 301., "悬停或用方向键查看", 11., false);
    }
    text(390., 148., "今天", 11., false);
    text(390., 165., &format!("{} 字", s.today_characters), 17., true);
    text(390., 197., "近 30 天（含今天）", 11., false);
    text(
        390.,
        214.,
        &format!("{} 字", s.last_30_days_characters),
        17.,
        true,
    );
    text(390., 246., "近 30 天平均识别耗时", 11., false);
    text(
        390.,
        263.,
        &s.mean_recognition_ms
            .map_or("暂无数据".into(), |ms| format!("{:.2} 秒", ms / 1000.)),
        17.,
        true,
    );
    text(
        390.,
        287.,
        &format!(
            "{} / {} 条有计时",
            s.recognition_samples, s.last_30_days_entries
        ),
        11.,
        false,
    );
    text(
        14.,
        322.,
        &format!(
            "非空白字符 · 口述与估算用 {} / {} 条有正文和时长的记录 · 打字 {} 字/分钟",
            s.recording_samples, s.entries, s.typing_per_minute
        ),
        11.,
        false,
    );
    if s.storage_warning {
        text(
            14.,
            338.,
            "本机历史可能不完整，请检查最近听写。",
            11.,
            false,
        );
    } else if s.entries == 0 {
        text(14., 338., "还没有已保存的听写。", 11., false);
    } else if s.missing_text > 0 {
        text(
            14.,
            338.,
            "缺少正文的记录未计字，热图用细框标出对应日期。",
            11.,
            false,
        );
    }
}

fn png(summary: &Overview) -> Option<Retained<NSData>> {
    let bitmap = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(), std::ptr::null_mut(), WIDTH as isize * 2, HEIGHT as isize * 2,
            8, 4, true, false, NSCalibratedRGBColorSpace, 0, 0,
        )?
    };
    bitmap.setSize(NSSize::new(WIDTH, HEIGHT));
    let context = NSGraphicsContext::graphicsContextWithBitmapImageRep(&bitmap)?;
    let appearance = NSAppearance::appearanceNamed(unsafe { NSAppearanceNameAqua })?;
    NSGraphicsContext::saveGraphicsState_class();
    NSGraphicsContext::setCurrentContext(Some(&context));
    appearance.performAsCurrentDrawingAppearance(&block2::RcBlock::new(|| render(summary, None)));
    NSGraphicsContext::restoreGraphicsState_class();
    unsafe {
        bitmap.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
    }
}

fn daily_list(owner: &Delegate, s: &Overview) {
    let mtm = owner.mtm();
    let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), rect(0., 0., 320., 260.));
    scroll.setHasVerticalScroller(true);
    let list = NSTextView::initWithFrame(
        NSTextView::alloc(mtm),
        rect(0., 0., scroll.contentSize().width, 260.),
    );
    list.setEditable(false);
    list.setRichText(false);
    list.setVerticallyResizable(true);
    list.setFont(Some(&NSFont::systemFontOfSize(13.)));
    let rows = s
        .days
        .iter()
        .rev()
        .map(day_label)
        .collect::<Vec<_>>()
        .join("\n");
    list.setString(&NSString::from_str(&rows));
    scroll.setDocumentView(Some(&list));
    let alert = owner.workflow_alert(
        "每日明细",
        "近 140 天，按本机完成日期从新到旧排列。",
        &["返回"],
    );
    alert.setAccessoryView(Some(&scroll));
    alert.runModal();
}

fn load(owner: &Delegate) -> Option<std::io::Result<Overview>> {
    let task = match OverviewTask::start(owner.ivars().controller.borrow().as_ref()?) {
        Ok(task) => task,
        Err(error) => return Some(Err(error)),
    };
    let alert = owner.workflow_alert("正在统计听写", "正在读取本机历史。", &["取消"]);
    let result = std::rc::Rc::new(RefCell::new(None));
    let output = result.clone();
    let owner = owner.retain();
    let window = alert.window();
    let tick = block2::RcBlock::new(move |_: std::ptr::NonNull<NSTimer>| {
        let app = NSApplication::sharedApplication(owner.mtm());
        if app.modalWindow().as_deref() != Some(&*window) {
            return;
        }
        let Ok(slot) = owner.ivars().controller.try_borrow() else {
            return;
        };
        let Some(c) = slot.as_ref().filter(|_| !owner.ivars().quitting.get()) else {
            app.stopModalWithCode(NSModalResponseCancel);
            return;
        };
        if let Some(value) = task.poll(c) {
            output.replace(Some(value));
            app.stopModalWithCode(NSModalResponseOK);
        }
    });
    let timer = unsafe { NSTimer::timerWithTimeInterval_repeats_block(0.02, true, &tick) };
    unsafe { NSRunLoop::currentRunLoop().addTimer_forMode(&timer, NSModalPanelRunLoopMode) };
    let action = alert.runModal();
    timer.invalidate();
    if action == NSModalResponseOK {
        result.take()
    } else {
        None
    }
}

pub(super) fn show(owner: &Delegate) {
    let mtm = owner.mtm();
    let Some(result) = load(owner) else {
        return;
    };
    if result
        .as_ref()
        .is_err_and(|error| error.kind() == std::io::ErrorKind::Interrupted)
    {
        owner
            .workflow_alert("历史已更新", "请重新打开听写回顾。", &["好"])
            .runModal();
        return;
    }
    let Ok(summary) = result else {
        owner
            .workflow_alert("无法读取听写回顾", "请检查本机历史后重试。", &["好"])
            .runModal();
        return;
    };
    let view = Review::build(mtm, summary);
    loop {
        let alert = owner.workflow_alert(
            "听写回顾",
            "全部已保存的听写，按完成日期统计。",
            &["关闭", "分享预览…", "每日明细"],
        );
        alert.setAccessoryView(Some(&view));
        alert.layout();
        alert.window().setInitialFirstResponder(Some(&view));
        let action = alert.runModal();
        alert.setAccessoryView(None);
        if owner.ivars().quitting.get() {
            return;
        }
        match action {
            value if value == NSAlertSecondButtonReturn => break,
            value if value == NSAlertThirdButtonReturn => daily_list(owner, &view.ivars().summary),
            _ => return,
        }
    }
    let Some(data) = png(&view.ivars().summary) else {
        owner
            .workflow_alert("无法生成图片", "请重试。", &["好"])
            .runModal();
        return;
    };
    let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) else {
        return;
    };
    let preview = NSImageView::initWithFrame(NSImageView::alloc(mtm), view.bounds());
    preview.setImage(Some(&image));
    let alert = owner.workflow_alert(
        "分享预览",
        "图片仅含汇总数据。导出后可自行分享。",
        &["取消", "导出 PNG…"],
    );
    alert.setAccessoryView(Some(&preview));
    if alert.runModal() != NSAlertSecondButtonReturn || owner.ivars().quitting.get() {
        return;
    }
    let panel = NSSavePanel::savePanel(mtm);
    panel.setNameFieldStringValue(ns_string!("VoicePort-听写回顾.png"));
    panel.setMessage(Some(ns_string!("请选择新文件名。")));
    if panel.runModal() != NSModalResponseOK || owner.ivars().quitting.get() {
        return;
    }
    let result = panel.URL().and_then(|url| url.path()).and_then(|path| {
        let mut file = std::fs::File::create_new(path.to_string()).ok()?;
        file.write_all(&data.to_vec()).ok()
    });
    if result.is_none() {
        owner
            .workflow_alert("导出失败", "请检查文件名和写入权限后重试。", &["好"])
            .runModal();
    }
}

#[cfg(debug_assertions)]
pub(super) fn verify(mtm: MainThreadMarker, output: &std::path::Path) {
    use crate::controller::recent_dictations::fixture::{
        SyntheticDictations, open_private_history,
    };
    use std::time::{Duration, SystemTime};
    let profile = tempfile::tempdir().unwrap();
    let mut rig = SyntheticDictations::new();
    open_private_history(&mut rig.controller, &profile.path().join("sources.json"));
    rig.set_focus_safe(true);
    let now = SystemTime::UNIX_EPOCH.elapsed().unwrap();
    for i in 0..28 {
        rig.set_completion_time(now - Duration::from_secs(i * 3 * 86400));
        let (g, _) = rig.begin_in_application("com.example.Private", false);
        rig.finish_with_timing(
            g,
            &"合成测试".repeat(1 + i as usize),
            Some(Duration::from_millis(800)),
        );
    }
    let task = OverviewTask::start(&rig.controller).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let summary = loop {
        if let Some(result) = task.poll(&rig.controller) {
            break result.unwrap();
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    };
    assert_eq!(summary.entries, 28);
    assert_eq!(summary.recording_ms, Some(280_000));
    assert_eq!(summary.mean_recognition_ms, Some(800.));
    let view = Review::build(mtm, summary);
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            view.bounds(),
            NSWindowStyleMask::Borderless,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    unsafe { window.setReleasedWhenClosed(false) };
    window.setContentView(Some(&view));
    for (name, theme) in unsafe {
        [
            ("light", NSAppearanceNameAqua),
            ("dark", NSAppearanceNameDarkAqua),
        ]
    } {
        window.setAppearance(NSAppearance::appearanceNamed(theme).as_deref());
        crate::app::quick_panel::fixture::capture_view(
            &window,
            &view,
            &output.join(format!("overview-{name}.png")),
        );
    }
    view.select(0);
    assert_eq!(view.ivars().selected.get(), 0);
    view.select(140);
    assert_eq!(view.ivars().selected.get(), 0);
    let data = png(&view.ivars().summary).unwrap();
    let image = NSBitmapImageRep::initWithData(NSBitmapImageRep::alloc(), &data).unwrap();
    assert_eq!(image.pixelsWide(), WIDTH as isize * 2);
    assert_eq!(image.pixelsHigh(), HEIGHT as isize * 2);
    std::fs::File::create_new(output.join("overview-export.png"))
        .unwrap()
        .write_all(&data.to_vec())
        .unwrap();
    assert!(!window.isVisible() && !window.isKeyWindow());
    window.close();
}
