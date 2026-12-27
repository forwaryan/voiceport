//! The interactive view and export share a renderer that accepts aggregates only.
use super::*;
use crate::controller::recent_dictations::overview::{Overview, OverviewTask};
use objc2::{AnyThread, Message, rc::Weak};
use objc2_foundation::{NSData, NSDictionary, NSIndexSet};
use std::io::Write;

const WIDTH: f64 = 536.;
const HEIGHT: f64 = 356.;
const STEP: f64 = 16.;
const LEFT: f64 = 38.;
const TOP: f64 = 170.;

struct State {
    // Overview contains a u128. Keep the Objective-C ivar pointer-aligned.
    summary: RefCell<Option<Box<Overview>>>,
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
            if let Some(summary) = self.ivars().summary.borrow().as_ref() {
                render(summary, Some(self.ivars().selected.get()));
            }
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool { true }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            let point = self.convertPoint_fromView(event.locationInWindow(), None);
            let x = (point.x - LEFT) / STEP;
            let y = (HEIGHT - point.y - TOP) / STEP;
            let summary = self.ivars().summary.borrow();
            if let Some(summary) = summary.as_ref() && (0. ..21.).contains(&x) && (0. ..7.).contains(&y) {
                let slot = x as usize * 7 + y as usize;
                if let Some(index) = slot.checked_sub(summary.days[0].weekday) {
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
    fn build(mtm: MainThreadMarker) -> Retained<Self> {
        let view = Self::alloc(mtm).set_ivars(State {
            summary: RefCell::new(None),
            selected: Cell::new(0),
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
        view.setAccessibilityHelp(Some(ns_string!(
            "方向键查看每日字数，左右切换周，上下切换天"
        )));
        view.setAccessibilityIdentifier(Some(ns_string!("voiceport.workbench.overview.chart")));
        view
    }

    fn display(&self, summary: Option<Overview>) {
        let label = summary
            .as_ref()
            .map(|s| NSString::from_str(&metrics(s).join("，")));
        let last = summary.as_ref().map(|s| s.days.len() - 1);
        self.ivars().summary.replace(summary.map(Box::new));
        self.setAccessibilityLabel(label.as_deref());
        self.setHidden(last.is_none());
        if let Some(last) = last {
            self.select(last);
        } else {
            self.setAccessibilityValueDescription(None);
        }
    }

    fn select(&self, index: usize) {
        if let Some(day) = self
            .ivars()
            .summary
            .borrow()
            .as_ref()
            .and_then(|s| s.days.get(index))
        {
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
    if selected.is_none() {
        NSColor::windowBackgroundColor().setFill();
        NSBezierPath::fillRect(rect(0., 0., WIDTH, HEIGHT));
    }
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

fn write_png(path: &std::path::Path, data: &NSData) -> std::io::Result<()> {
    std::fs::File::create_new(path)?.write_all(&data.to_vec())
}

fn preview_size(visible: NSSize, full: NSSize) -> Option<NSSize> {
    let margin = 12.;
    let available_width = visible.width - 2. * margin - (full.width - WIDTH);
    let available_height = visible.height - 2. * margin - (full.height - HEIGHT);
    let scale = (available_width / WIDTH)
        .min(available_height / HEIGHT)
        .min(1.);
    let size = NSSize::new((WIDTH * scale).floor(), (HEIGHT * scale).floor());
    (size.width >= 1. && size.height >= 1.).then_some(size)
}

fn share_alert(owner: &Delegate, data: &NSData, visible: NSRect) -> Retained<NSAlert> {
    let Some(image) = NSImage::initWithData(NSImage::alloc(), data).filter(|image| image.isValid())
    else {
        return owner.workflow_alert(
            "无法预览图片",
            "图片解码失败，请重新打开分享预览。",
            &["关闭"],
        );
    };
    let preview =
        NSImageView::initWithFrame(NSImageView::alloc(owner.mtm()), rect(0., 0., WIDTH, HEIGHT));
    preview.setImage(Some(&image));
    preview.setImageAlignment(NSImageAlignment::AlignCenter);
    preview.setImageScaling(NSImageScaling::ScaleProportionallyDown);
    let alert = owner.workflow_alert(
        "分享预览",
        "图片仅含汇总数据。导出后可自行分享。",
        &["取消", "导出 PNG…"],
    );
    alert.setAccessoryView(Some(&preview));
    // Measure AppKit's title, text, buttons and insets before fitting the image.
    alert.layout();
    let window = alert.window();
    let too_small = || {
        owner.workflow_alert(
            "无法预览图片",
            "请将工作台移至更大的屏幕后重试。",
            &["关闭"],
        )
    };
    let Some(size) = preview_size(visible.size, window.frame().size) else {
        return too_small();
    };
    if size != preview.frame().size {
        preview.setFrameSize(size);
        alert.layout();
    }
    let size = window.frame().size;
    if size.width > visible.size.width || size.height > visible.size.height {
        return too_small();
    }
    window.setFrameOrigin(NSPoint::new(
        visible.origin.x + (visible.size.width - size.width) / 2.,
        visible.origin.y + (visible.size.height - size.height) / 2.,
    ));
    alert
}

// Read directly from the chart's aggregate snapshot; never retain a second
// history copy or start a separate scan when switching views.
struct DayTableState {
    owner: Weak<Page>,
}

define_class!(
    #[unsafe(super = NSTableView)]
    #[thread_kind = MainThreadOnly]
    #[ivars = DayTableState]
    struct DayTable;

    impl DayTable {
        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            if event.keyCode() == 53 && let Some(page) = self.ivars().owner.load() {
                page.toggle_days(sel!(showOverviewDays:), &page.ivars().daily);
                return;
            }
            unsafe { msg_send![super(self), keyDown: event] }
        }
    }

    unsafe impl NSObjectProtocol for DayTable {}
    unsafe impl NSControlTextEditingDelegate for DayTable {}
    unsafe impl NSTableViewDataSource for DayTable {
        #[unsafe(method(numberOfRowsInTableView:))]
        fn number_of_rows(&self, _table: &NSTableView) -> isize {
            self.ivars().owner.load().map_or(0, |page| {
                page.ivars().chart.ivars().summary.borrow().as_ref().map_or(0, |s| s.days.len() as isize)
            })
        }
    }

    unsafe impl NSTableViewDelegate for DayTable {
        #[unsafe(method_id(tableView:viewForTableColumn:row:))]
        fn cell(&self, _table: &NSTableView, column: Option<&NSTableColumn>, row: isize) -> Option<Retained<NSView>> {
            self.cell_for(column, row)
        }
    }
);

impl DayTable {
    fn cell_for(&self, column: Option<&NSTableColumn>, row: isize) -> Option<Retained<NSView>> {
        let column = column?;
        let page = self.ivars().owner.load()?;
        let summary = page.ivars().chart.ivars().summary.borrow();
        let day = summary.as_ref()?.days.iter().rev().nth(row as usize)?;
        let id = column.identifier();
        let count = *id == *ns_string!("count");
        let value = if count {
            format!("{} 字", day.characters)
        } else if *id == *ns_string!("date") {
            day.date.clone()
        } else if day.missing_text > 0 {
            format!("{} 条缺正文", day.missing_text)
        } else {
            String::new()
        };
        let title = NSString::from_str(&value);
        drop(summary);
        let cell = unsafe { self.makeViewWithIdentifier_owner(&id, None) }
            .and_then(|view| view.downcast::<NSTableCellView>().ok())
            .unwrap_or_else(|| {
                let cell = NSTableCellView::initWithFrame(
                    NSTableCellView::alloc(self.mtm()),
                    rect(0., 0., column.width(), 26.),
                );
                cell.setIdentifier(Some(&id));
                let label = NSTextField::labelWithString(ns_string!(""), self.mtm());
                // Match AppKit’s header text edges rather than guessing a theme-dependent inset.
                let bounds = rect(0., 0., column.width(), 26.);
                let title = column.headerCell().titleRectForBounds(bounds);
                let inset = if count {
                    bounds.max().x - title.max().x
                } else {
                    title.min().x
                };
                let inset = inset.clamp(0., 12.);
                label.setFrame(rect(inset, 3., column.width() - 2. * inset, 20.));
                label.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
                label.setFont(Some(&NSFont::monospacedDigitSystemFontOfSize_weight(
                    13.,
                    unsafe { NSFontWeightRegular },
                )));
                if count {
                    label.setAlignment(NSTextAlignment::Right);
                } else if *id == *ns_string!("missing") {
                    label.setAlignment(NSTextAlignment::Center);
                }
                cell.addSubview(&label);
                unsafe { cell.setTextField(Some(&label)) };
                cell
            });
        let label = unsafe { cell.textField() }?;
        label.setStringValue(&title);
        label.setAccessibilityLabel(Some(&NSString::from_str(&format!(
            "{}，{}",
            column.title(),
            value
        ))));
        label.setToolTip(Some(&title));
        Some(cell.into_super())
    }

    fn build(page: &Page, scroll: &NSScrollView) -> Retained<Self> {
        let mtm = page.mtm();
        let table = Self::alloc(mtm).set_ivars(DayTableState {
            owner: Weak::from_retained(&page.retain()),
        });
        let table: Retained<Self> = unsafe {
            msg_send![super(table), initWithFrame: rect(0.,0.,scroll.contentSize().width,0.)]
        };
        table.setStyle(NSTableViewStyle::Plain);
        table.setRowSizeStyle(NSTableViewRowSizeStyle::Custom);
        table.setRowHeight(26.);
        table.setIntercellSpacing(NSSize::new(0., 0.));
        table.setUsesAlternatingRowBackgroundColors(true);
        table.setAllowsColumnReordering(false);
        table.setAllowsColumnResizing(false);
        table.setColumnAutoresizingStyle(
            NSTableViewColumnAutoresizingStyle::FirstColumnOnlyAutoresizingStyle,
        );
        table.setAccessibilityIdentifier(Some(ns_string!("voiceport.workbench.overview.days")));
        table.setAccessibilityLabel(Some(ns_string!(
            "每日明细，近 140 天，按本机完成日期从新到旧排列"
        )));
        table.setAccessibilityHelp(Some(ns_string!("上下键选择日期，按 Esc 返回听写回顾")));
        for (id, title, width) in [
            ("date", "日期", 180.),
            ("count", "字数", 160.),
            ("missing", "备注", 160.),
        ] {
            let column = NSTableColumn::initWithIdentifier(
                NSTableColumn::alloc(mtm),
                &NSString::from_str(id),
            );
            column.setTitle(&NSString::from_str(title));
            column.setWidth(width);
            column.setEditable(false);
            if id == "count" {
                column.headerCell().setAlignment(NSTextAlignment::Right);
            } else if id == "missing" {
                column.headerCell().setAlignment(NSTextAlignment::Center);
            }
            table.addTableColumn(&column);
        }
        unsafe {
            table.setDataSource(Some(ProtocolObject::from_ref(&*table)));
            table.setDelegate(Some(ProtocolObject::from_ref(&*table)));
        }
        scroll.setDocumentView(Some(&table));
        table.sizeToFit();
        table
    }
}

pub(in crate::app) struct PageState {
    owner: Weak<Delegate>,
    revision: Cell<Option<u64>>,
    task: RefCell<Option<OverviewTask>>,
    chart: Retained<Review>,
    status: Retained<NSTextField>,
    reload: Retained<NSButton>,
    daily: Retained<NSButton>,
    detail: Retained<NSView>,
    table: OnceCell<Retained<DayTable>>,
    share: Retained<NSButton>,
}

define_class!(
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    #[ivars = PageState]
    pub(in crate::app) struct Page;

    impl Page {
        #[unsafe(method(viewDidHide))]
        fn view_did_hide(&self) {
            let _: () = unsafe { msg_send![super(self), viewDidHide] };
            self.clear_display();
        }

        #[unsafe(method(viewDidUnhide))]
        fn view_did_unhide(&self) {
            let _: () = unsafe { msg_send![super(self), viewDidUnhide] };
            self.refresh_from_owner();
        }

        #[unsafe(method(toggleOverviewScan:))]
        fn toggle_scan(&self, sender: &NSButton) {
            let iv = self.ivars();
            if !std::ptr::eq(sender, &*iv.reload) || sender.isHidden() { return; }
            if iv.task.take().is_some() {
                self.show_status("已取消统计。", false);
            } else {
                iv.revision.set(None);
                self.refresh_from_owner();
            }
        }

        #[unsafe(method(showOverviewDays:))]
        fn toggle_days(&self, sender: &NSButton) {
            let iv = self.ivars();
            if let Some(owner) = iv.owner.load() && std::ptr::eq(sender, &*iv.daily) && self.is_current(&owner) {
                self.show_days(iv.detail.isHidden());
            }
        }

        #[unsafe(method(previewOverview:))]
        fn preview(&self, sender: &NSButton) {
            let iv = self.ivars();
            if let Some(owner) = iv.owner.load() && std::ptr::eq(sender, &*iv.share) && self.is_current(&owner) {
                self.share(&owner);
            }
        }
    }
);

impl Page {
    pub(in crate::app) fn build(owner: &Delegate, frame: NSRect) -> Retained<Self> {
        let mtm = owner.mtm();
        let button = |title: &str, x, width| {
            let button = unsafe {
                NSButton::buttonWithTitle_target_action(&NSString::from_str(title), None, None, mtm)
            };
            button.setBezelStyle(NSBezelStyle::Push);
            button.setContentTintColor(Some(&NSColor::labelColor()));
            button.setFrame(rect(x, 8., width, 32.));
            button
        };
        let page = Self::alloc(mtm).set_ivars(PageState {
            owner: Weak::from_retained(&owner.retain()),
            revision: Cell::new(None),
            task: RefCell::new(None),
            chart: Review::build(mtm),
            status: NSTextField::labelWithString(ns_string!(""), mtm),
            reload: button("重试", 232., 108.),
            daily: button("每日明细", 326., 108.),
            detail: NSView::initWithFrame(NSView::alloc(mtm), rect(18., 48., WIDTH, HEIGHT)),
            table: OnceCell::new(),
            share: button("分享预览…", 438., 116.),
        });
        let page: Retained<Self> = unsafe { msg_send![super(page), initWithFrame: frame] };
        let iv = page.ivars();
        iv.chart
            .setFrameOrigin(NSPoint::new((frame.size.width - WIDTH) / 2., 48.));
        iv.status
            .setFrame(rect(18., 218., frame.size.width - 36., 24.));
        iv.status.setAlignment(NSTextAlignment::Center);
        iv.status.setFont(Some(&NSFont::systemFontOfSize(15.)));
        page.addSubview(&iv.chart);
        let title = owner.label(&iv.detail, "每日明细", rect(12., 324., 120., 24.), 17.);
        title.setFont(Some(&NSFont::systemFontOfSize_weight(17., unsafe {
            NSFontWeightSemibold
        })));
        let note = owner.caption(
            &iv.detail,
            "近 140 天  ·  本机完成日期从新到旧",
            rect(140., 324., 384., 20.),
        );
        note.setAlignment(NSTextAlignment::Right);
        let scroll =
            NSScrollView::initWithFrame(NSScrollView::alloc(mtm), rect(0., 0., WIDTH, 314.));
        scroll.setHasVerticalScroller(true);
        scroll.setHasHorizontalScroller(false);
        scroll.setAutohidesScrollers(true);
        iv.detail.addSubview(&scroll);
        let _ = iv.table.set(DayTable::build(&page, &scroll));
        page.addSubview(&iv.detail);
        page.addSubview(&iv.status);
        for (button, action, id) in [
            (&iv.reload, sel!(toggleOverviewScan:), "reload"),
            (&iv.daily, sel!(showOverviewDays:), "daily"),
            (&iv.share, sel!(previewOverview:), "share"),
        ] {
            unsafe {
                button.setTarget(Some(&*page));
                button.setAction(Some(action));
            }
            button.setAccessibilityIdentifier(Some(&NSString::from_str(&format!(
                "voiceport.workbench.overview.{id}"
            ))));
            page.addSubview(button);
        }
        page.clear_display();
        page
    }

    pub(in crate::app) fn key_views(&self) -> [&NSView; 5] {
        let iv = self.ivars();
        [&iv.chart, self.table(), &iv.daily, &iv.share, &iv.reload]
    }

    fn table(&self) -> &DayTable {
        self.ivars().table.get().unwrap()
    }

    fn show_days(&self, visible: bool) {
        let iv = self.ivars();
        iv.chart.setHidden(visible);
        iv.detail.setHidden(!visible);
        iv.daily.setKeyEquivalent(if visible {
            ns_string!("\u{1b}")
        } else {
            ns_string!("")
        });
        iv.daily.setTitle(if visible {
            ns_string!("返回")
        } else {
            ns_string!("每日明细")
        });
        let target: &NSView = if visible {
            let table = self.table();
            let has_missing = iv
                .chart
                .ivars()
                .summary
                .borrow()
                .as_ref()
                .is_some_and(|s| s.days.iter().any(|day| day.missing_text > 0));
            let notes = table
                .tableColumnWithIdentifier(ns_string!("missing"))
                .unwrap();
            notes.setHidden(!has_missing);
            table.sizeToFit();
            table.reloadData();
            table.selectRowIndexes_byExtendingSelection(&NSIndexSet::indexSetWithIndex(0), false);
            table.scrollRowToVisible(0);
            table
        } else {
            &iv.chart
        };
        if let Some(window) = self.window() {
            window.makeFirstResponder(Some(target));
        }
    }

    pub(in crate::app) fn clear_display(&self) {
        let iv = self.ivars();
        iv.task.take();
        iv.revision.set(None);
        self.show_status("", false);
        iv.reload.setHidden(true);
    }

    fn show_status(&self, message: &str, loading: bool) {
        let iv = self.ivars();
        iv.detail.setHidden(true);
        iv.daily.setKeyEquivalent(ns_string!(""));
        iv.daily.setTitle(ns_string!("每日明细"));
        iv.chart.display(None);
        self.table().reloadData();
        iv.daily.setHidden(true);
        iv.share.setHidden(true);
        iv.status.setStringValue(&NSString::from_str(message));
        iv.status.setHidden(message.is_empty());
        iv.reload.setTitle(if loading {
            ns_string!("取消统计")
        } else {
            ns_string!("重试")
        });
        iv.reload.setHidden(false);
    }

    fn refresh_from_owner(&self) {
        if let Some(owner) = self.ivars().owner.load()
            && let Ok(slot) = owner.ivars().controller.try_borrow()
            && let Some(c) = slot.as_ref()
        {
            self.refresh(c);
        }
    }

    pub(in crate::app) fn refresh(&self, c: &Controller) {
        if self.isHiddenOrHasHiddenAncestor() {
            return;
        }
        let iv = self.ivars();
        if iv.owner.load().is_none_or(|o| o.ivars().quitting.get()) {
            self.clear_display();
            return;
        }
        let revision = c.history_revision();
        if iv.revision.replace(Some(revision)) != Some(revision) {
            iv.task.take();
            self.show_status("正在统计本机听写…", true);
            match OverviewTask::start(c) {
                Ok(task) => {
                    iv.task.replace(Some(task));
                }
                Err(_) => self.show_status("无法读取听写回顾，请检查本机历史。", false),
            }
            return;
        }
        let result = iv.task.borrow().as_ref().and_then(|task| task.poll(c));
        if let Some(result) = result {
            iv.task.take();
            match result {
                Ok(summary) => {
                    iv.status.setHidden(true);
                    iv.reload.setHidden(true);
                    iv.chart.display(Some(summary));
                    iv.daily.setHidden(false);
                    iv.share.setHidden(false);
                }
                Err(_) => self.show_status("无法读取听写回顾，请检查本机历史。", false),
            }
        }
    }

    fn is_current(&self, owner: &Delegate) -> bool {
        !self.isHiddenOrHasHiddenAncestor()
            && !owner.ivars().quitting.get()
            && self.ivars().chart.ivars().summary.borrow().is_some()
            && owner.ivars().controller.try_borrow().is_ok_and(|slot| {
                slot.as_ref()
                    .is_some_and(|c| self.ivars().revision.get() == Some(c.history_revision()))
            })
    }

    fn share(&self, owner: &Delegate) {
        let mtm = owner.mtm();
        let visible = self
            .window()
            .and_then(|window| window.screen())
            .or_else(|| NSScreen::mainScreen(mtm))
            .map_or(rect(0., 0., 640., 480.), |screen| screen.visibleFrame());
        self.share_with(owner, visible, png, NSAlert::runModal, || {
            let panel = NSSavePanel::savePanel(mtm);
            panel.setNameFieldStringValue(ns_string!("VoicePort-听写回顾.png"));
            panel.setMessage(Some(ns_string!("请选择新文件名。")));
            if panel.runModal() != NSModalResponseOK {
                return Ok(None);
            }
            let path = panel
                .URL()
                .and_then(|url| url.path())
                .ok_or(std::io::ErrorKind::InvalidInput)?;
            Ok(Some(std::path::PathBuf::from(path.to_string())))
        });
    }

    fn share_with(
        &self,
        owner: &Delegate,
        visible: NSRect,
        render: impl FnOnce(&Overview) -> Option<Retained<NSData>>,
        mut present: impl FnMut(&NSAlert) -> NSModalResponse,
        destination: impl FnOnce() -> std::io::Result<Option<std::path::PathBuf>>,
    ) {
        let iv = self.ivars();
        let revision = iv.revision.get();
        let still_current = || iv.revision.get() == revision && self.is_current(owner);
        if !still_current() {
            return;
        }
        let focus = self.window().and_then(|window| {
            let view = window.firstResponder()?.downcast::<NSView>().ok()?;
            view.isDescendantOf(self).then_some((window, view))
        });
        let data = iv
            .chart
            .ivars()
            .summary
            .borrow()
            .as_deref()
            .and_then(render);
        if let Some(data) = data {
            let alert = share_alert(owner, &data, visible);
            if present(&alert) == NSAlertSecondButtonReturn
                && alert.accessoryView().is_some()
                && still_current()
            {
                let target = destination();
                if still_current()
                    && target
                        .and_then(|path| path.map_or(Ok(()), |path| write_png(&path, &data)))
                        .is_err()
                {
                    present(&owner.workflow_alert(
                        "导出失败",
                        "请检查文件名和写入权限后重试。",
                        &["关闭"],
                    ));
                }
            }
        } else {
            present(&owner.workflow_alert("无法生成图片", "请重试。", &["关闭"]));
        }
        if let Some((window, view)) = focus
            && still_current()
            && view.window().as_deref() == Some(&*window)
            && !view.isHiddenOrHasHiddenAncestor()
            && window.firstResponder().as_deref() != Some(&*view as &NSResponder)
        {
            window.makeFirstResponder(Some(&view));
        }
    }
}

#[cfg(debug_assertions)]
mod share_fixture;

#[cfg(debug_assertions)]
pub(in crate::app) fn verify(mtm: MainThreadMarker, output: Option<&std::path::Path>) {
    use crate::controller::recent_dictations::fixture::{
        SyntheticDictations, open_private_history,
    };
    use std::time::{Duration, SystemTime};
    let profile = tempfile::tempdir().unwrap();
    let mut rig = SyntheticDictations::new();
    open_private_history(&mut rig.controller, &profile.path().join("sources.json"));
    rig.set_focus_safe(true);
    let now = SystemTime::UNIX_EPOCH.elapsed().unwrap();
    use crate::app::workbench::Page as Route;
    let owner = Delegate::new(mtm);
    let window = owner.prepare_workbench(Some(Route::History));
    let shell = owner.ivars().workbench.get().unwrap();
    let page = owner.ivars().overview_page.get().unwrap();
    let iv = page.ivars();
    let view = &iv.chart;
    let sidebar = window
        .initialFirstResponder()
        .unwrap()
        .downcast::<NSTableView>()
        .unwrap();
    let show = || {
        sidebar.selectRowIndexes_byExtendingSelection(
            &objc2_foundation::NSIndexSet::indexSetWithIndex(3),
            false,
        );
        assert_eq!(shell.selected_page(), Some(Route::Overview));
        assert!(!page.isHidden());
    };
    let wait = || {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while iv.task.borrow().is_some() {
            page.refresh_from_owner();
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(page.is_current(&owner));
    };
    let (g, _) = rig.begin_in_application("com.example.Private", false);
    rig.finish(g, "旧记录");
    owner
        .ivars()
        .controller
        .replace(Some(std::mem::take(&mut rig.controller)));
    show();
    assert!(iv.task.borrow().is_some() && iv.share.isHidden());
    unsafe { iv.reload.performClick(None) };
    assert!(iv.task.borrow().is_none() && view.isHidden());
    page.refresh_from_owner();
    assert!(iv.task.borrow().is_none());
    unsafe { iv.reload.performClick(None) };
    wait();
    {
        let summary = view.ivars().summary.borrow();
        let s = summary.as_ref().unwrap();
        assert_eq!(metrics(s), ["3 字", "暂无数据", "暂无数据", "暂无数据"]);
        assert_eq!(s.mean_recognition_ms, None);
    }
    let clear = || {
        owner
            .ivars()
            .controller
            .borrow_mut()
            .as_mut()
            .unwrap()
            .clear_recent_dictations()
            .unwrap();
        assert!(!page.is_current(&owner));
        page.refresh_from_owner();
        assert!(view.isHidden() && iv.share.isHidden() && iv.daily.isHidden());
        assert!(iv.detail.isHidden());
        assert_eq!(page.table().numberOfRows(), 0);
        wait();
        assert_eq!(view.ivars().summary.borrow().as_ref().unwrap().entries, 0);
    };
    clear();
    shell.select(Route::History);
    assert!(view.ivars().summary.borrow().is_none());
    rig.controller = owner.ivars().controller.take().unwrap();
    for i in 0..28 {
        rig.set_completion_time(now - Duration::from_secs(i * 3 * 86400));
        let (g, _) = rig.begin_in_application("com.example.Private", false);
        rig.finish_with_timing(
            g,
            &"合成测试".repeat(1 + i as usize),
            Some(Duration::from_millis(800)),
        );
    }
    owner
        .ivars()
        .controller
        .replace(Some(std::mem::take(&mut rig.controller)));
    show();
    shell.select(Route::Files);
    assert!(iv.task.borrow().is_none());
    show();
    wait();
    assert_eq!(
        unsafe { sidebar.nextKeyView() }.as_deref(),
        Some(&**view as &NSView)
    );
    assert_eq!(
        unsafe { view.nextKeyView() }.as_deref(),
        Some(page.table() as &NSView)
    );
    assert_eq!(
        unsafe { iv.daily.nextKeyView() }.as_deref(),
        Some(&*iv.share as &NSView)
    );
    assert!(window.makeFirstResponder(Some(&**view as &NSView)));
    assert!(!iv.daily.isHidden() && !iv.share.isHidden());
    assert!(iv.daily.frame().max().x < iv.share.frame().min().x);
    for (name, theme, size) in unsafe {
        [
            ("light", NSAppearanceNameAqua, window.contentMinSize()),
            ("dark", NSAppearanceNameDarkAqua, NSSize::new(1030., 680.)),
        ]
    } {
        window.setContentSize(size);
        window.setAppearance(NSAppearance::appearanceNamed(theme).as_deref());
        let content = window.contentView().unwrap();
        assert_eq!(page.bounds(), shell.page_bounds());
        for control in [view.frame(), iv.daily.frame(), iv.share.frame()] {
            assert!(control.min().x >= 0. && control.min().y >= 0.);
            assert!(
                control.max().x <= page.bounds().max().x
                    && control.max().y <= page.bounds().max().y
            );
        }
        if let Some(output) = output {
            crate::app::quick_panel::fixture::capture_view(
                window,
                &content,
                &output.join(format!("overview-{name}.png")),
            );
        }
    }
    let key = |code, character: &str| {
        let chars = NSString::from_str(character);
        let flags = if code == 48 || code == 53 {
            NSEventModifierFlags::empty()
        } else {
            NSEventModifierFlags::Function
        };
        let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            NSEventType::KeyDown, NSPoint::ZERO, flags, 0., window.windowNumber(), None, &chars, &chars, false, code,
        ).unwrap();
        window.sendEvent(&event);
        view.ivars().selected.get()
    };
    let slot = view.ivars().summary.borrow().as_ref().unwrap().days[0].weekday;
    let point = view.convertPoint_toView(
        NSPoint::new(LEFT + STEP / 2., HEIGHT - TOP - (slot as f64 + 0.5) * STEP),
        None,
    );
    let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        NSEventType::LeftMouseDown, point, NSEventModifierFlags::empty(), 0., window.windowNumber(), None, 0, 1, 1.,
    ).unwrap();
    view.mouseDown(&event);
    assert_eq!(view.ivars().selected.get(), 0);
    view.select(139);
    assert_eq!(key(123, "\u{f702}"), 132);
    assert_eq!(key(126, "\u{f700}"), 131);
    assert_eq!(key(125, "\u{f701}"), 132);
    assert_eq!(key(124, "\u{f703}"), 139);
    view.select(0);
    assert_eq!(view.ivars().selected.get(), 0);
    view.select(140);
    assert_eq!(view.ivars().selected.get(), 0);
    let table = page.table();
    unsafe { iv.daily.performClick(None) };
    assert!(view.isHidden() && !iv.detail.isHidden() && !iv.share.isHidden());
    assert!(page.is_current(&owner));
    assert_eq!(iv.daily.title().to_string(), "返回");
    assert_eq!(table.numberOfRows(), 140);
    assert_eq!(table.selectedRow(), 0);
    assert_eq!(
        window.firstResponder().as_deref(),
        Some(table as &NSResponder)
    );
    let notes = table
        .tableColumnWithIdentifier(ns_string!("missing"))
        .unwrap();
    assert!(notes.isHidden());
    let scroll = table.enclosingScrollView().unwrap();
    let initial_style = scroll.scrollerStyle();
    for style in [NSScrollerStyle::Legacy, NSScrollerStyle::Overlay] {
        scroll.setScrollerStyle(style);
        scroll.layoutSubtreeIfNeeded();
        assert!(table.frame().size.width <= scroll.contentSize().width + 0.5);
    }
    scroll.setScrollerStyle(initial_style);
    let top = scroll.documentVisibleRect().origin.y;
    let cell = |column, row| {
        let cell = table
            .viewAtColumn_row_makeIfNecessary(column, row, true)
            .unwrap()
            .downcast::<NSTableCellView>()
            .unwrap();
        unsafe { cell.textField() }.unwrap()
    };
    for (name, theme, size) in unsafe {
        [
            ("light", NSAppearanceNameAqua, window.contentMinSize()),
            ("dark", NSAppearanceNameDarkAqua, NSSize::new(1030., 680.)),
        ]
    } {
        window.setContentSize(size);
        window.setAppearance(NSAppearance::appearanceNamed(theme).as_deref());
        let content = window.contentView().unwrap();
        content.layoutSubtreeIfNeeded();
        assert!(scroll.documentVisibleRect().size.width >= table.frame().size.width - 0.5);
        let cols = table.tableColumns();
        let width = cols
            .iter()
            .filter(|c| !c.isHidden())
            .map(|c| c.width())
            .sum::<f64>();
        assert!((width - scroll.contentSize().width).abs() < 0.5);
        assert_eq!(cell(1, 0).alignment(), NSTextAlignment::Right);
        assert_eq!(cell(1, 0).stringValue().to_string(), "4 字");
        assert_eq!(cell(1, 1).stringValue().to_string(), "0 字");
        assert_eq!(
            NSAccessibility::accessibilityLabel(&*cell(1, 1))
                .unwrap()
                .to_string(),
            "字数，0 字"
        );
        if let Some(output) = output {
            crate::app::quick_panel::fixture::capture_view(
                window,
                &content,
                &output.join(format!("overview-days-{name}.png")),
            );
        }
    }
    key(125, "\u{f701}");
    assert_eq!(table.selectedRow(), 1);
    key(126, "\u{f700}");
    assert_eq!(table.selectedRow(), 0);
    for row in 1..140 {
        key(125, "\u{f701}");
        assert_eq!(table.selectedRow(), row);
        scroll.layoutSubtreeIfNeeded();
        let visible = scroll.documentVisibleRect();
        let frame = table.rectOfRow(row);
        assert!(frame.min().y >= visible.min().y && frame.max().y <= visible.max().y);
    }
    assert!(scroll.documentVisibleRect().origin.y > 0.);
    let days = view.ivars().summary.borrow();
    for (row, day) in days.as_ref().unwrap().days.iter().rev().enumerate() {
        assert_eq!(cell(0, row as isize).stringValue().to_string(), day.date);
        assert_eq!(
            cell(1, row as isize).stringValue().to_string(),
            format!("{} 字", day.characters)
        );
    }
    drop(days);
    view.ivars().summary.borrow_mut().as_mut().unwrap().days[0].missing_text = 2;
    page.show_days(true);
    assert!(!notes.isHidden());
    table.scrollRowToVisible(139);
    assert_eq!(cell(2, 139).stringValue().to_string(), "2 条缺正文");
    assert_eq!(cell(1, 139).stringValue().to_string(), "0 字");
    assert_eq!(cell(2, 138).stringValue().to_string(), "");
    view.ivars().summary.borrow_mut().as_mut().unwrap().days[0].missing_text = 0;
    key(53, "\u{1b}");
    assert!(!view.isHidden() && iv.detail.isHidden());
    assert_eq!(view.ivars().selected.get(), 0);
    assert_eq!(
        window.firstResponder().as_deref(),
        Some(&**view as &NSResponder)
    );
    unsafe { iv.daily.performClick(None) };
    assert_eq!(scroll.documentVisibleRect().origin.y, top);
    assert!(notes.isHidden());
    assert_eq!(
        unsafe { table.nextKeyView() }.as_deref(),
        Some(&*iv.daily as &NSView)
    );
    for (index, button) in [&iv.daily, &iv.share].into_iter().enumerate() {
        if NSApplication::sharedApplication(mtm).isFullKeyboardAccessEnabled() {
            for _ in 0..=index {
                key(48, "\t");
            }
        } else {
            assert!(window.makeFirstResponder(Some(&**button)));
        }
        assert_eq!(
            window.firstResponder().as_deref(),
            Some(&**button as &NSResponder)
        );
        key(53, "\u{1b}");
        assert!(!view.isHidden() && iv.detail.isHidden());
        assert_eq!(
            window.firstResponder().as_deref(),
            Some(&**view as &NSResponder)
        );
        assert_eq!(iv.daily.keyEquivalent().to_string(), "");
        unsafe { iv.daily.performClick(None) };
    }
    unsafe { iv.daily.performClick(None) };
    assert!(!view.isHidden() && iv.detail.isHidden());
    unsafe { iv.daily.performClick(None) };
    assert!(page.is_current(&owner));
    {
        let summary = view.ivars().summary.borrow();
        let s = summary.as_ref().unwrap();
        assert_eq!(s.entries, 28);
        assert_eq!(s.recording_ms, Some(280_000));
        assert_eq!(s.mean_recognition_ms, Some(800.));
    }
    let path = output.unwrap_or(profile.path()).join("overview-export.png");
    share_fixture::verify(page, &owner, &path, clear);
    assert!(!window.isVisible() && !window.isKeyWindow());
    window.close();
    assert!(view.ivars().summary.borrow().is_none());
    println!(
        "PASS workbench overview: navigation, cancel, retry, missing timing, clear, daily rows and exclusive PNG export"
    );
}
