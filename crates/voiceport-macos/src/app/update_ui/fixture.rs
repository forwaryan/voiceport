use super::*;
use serde_json::json;

#[cfg(target_arch = "aarch64")]
mod scheduled;
mod trace_copy;
mod workbench_actions;
pub(super) use workbench_actions::WorkbenchActions;

pub(in crate::app) fn release(version: &str, with_asset: bool) -> Vec<u8> {
    let assets = if with_asset {
        json!([{
            "id": 23,
            "name": "VoicePort-macos-arm64.zip",
            "digest": format!("sha256:{}", "ab".repeat(32)),
            "size": 1234,
            "state": "uploaded",
        }])
    } else {
        json!([])
    };
    serde_json::to_vec(&json!({
        "tag_name": format!("v{version}"),
        "draft": false,
        "prerelease": false,
        "assets": assets,
    }))
    .unwrap()
}

fn verify_workbench_actions(window: &NSWindow, page: &page::Page, idle: &UpdateViewSnapshot) {
    use UpdateViewPhase::*;
    let original_appearance = window.appearance();
    let default_size = window.contentView().unwrap().bounds().size;
    let long_version = "0.3.33+".to_owned() + &"synthetic-build-metadata.".repeat(4) + "local";
    const LONG_ERROR: &str = "合成夹具：更新包校验失败。文件已删除，可以重新下载同一候选版本。如果再次失败，请检查下载连接后打开发布页查看手动安装说明。此处使用长文字验收换行和错误反馈。";
    let snapshot = |phase, auto_install| UpdateViewSnapshot {
        phase,
        auto_install,
        latest_version: (phase != Idle && phase != Checking).then(|| long_version.clone()),
        reason: (phase == DownloadFailed).then_some(LONG_ERROR),
        ..idle.clone()
    };
    let sidebar = window.initialFirstResponder().unwrap();
    let sidebar: &NSResponder = &sidebar;
    let action_frames = page.actions().map(|button| button.frame());
    for pair in action_frames.windows(2) {
        let (left, right) = (pair[0], pair[1]);
        assert!(left.origin.x + left.size.width <= right.origin.x);
    }
    let cases: [(UpdateViewPhase, bool, &[&NSButton]); 9] = [
        (Idle, false, &[&page.check]),
        (Checking, false, &[]),
        (Available, false, &[&page.check, &page.download]),
        (Downloading, true, &[&page.cancel]),
        (Downloading, false, &[]),
        (Ready, true, &[&page.check, &page.cancel]),
        (Ready, false, &[&page.check, &page.install]),
        (CheckFailed, false, &[&page.check, &page.release]),
        (
            DownloadFailed,
            false,
            &[&page.check, &page.download, &page.release],
        ),
    ];
    for size in [default_size, window.contentMinSize()] {
        window.setContentSize(size);
        for theme in unsafe { [NSAppearanceNameAqua, NSAppearanceNameDarkAqua] } {
            let appearance = NSAppearance::appearanceNamed(theme).unwrap();
            window.setAppearance(Some(&appearance));
            assert_eq!(page.status.effectiveAppearance().name(), appearance.name());
            for (phase, auto_install, expected) in cases {
                let snapshot = snapshot(phase, auto_install);
                page.render(&snapshot);
                let visible = page
                    .actions()
                    .map(|button| &**button)
                    .into_iter()
                    .filter(|button| {
                        assert_eq!(button.isEnabled(), !button.isHidden());
                        !button.isHidden()
                    })
                    .collect::<Vec<_>>();
                assert_eq!(visible, expected, "wrong AppKit actions for {phase:?}");
                assert_eq!(page.actions().map(|button| button.frame()), action_frames);
                for button in visible {
                    let frame = button.frame();
                    let status = page.status.frame();
                    assert!(frame.origin.y + frame.size.height <= status.origin.y);
                    assert!(status.origin.y - (frame.origin.y + frame.size.height) <= 8.);
                    assert!(
                        frame.origin.x + frame.size.width <= status.origin.x + status.size.width
                    );
                    let required = button.cell().unwrap().cellSize().width;
                    assert!(
                        required <= frame.size.width,
                        "{} in {phase:?} requires {required} pt, has {} pt",
                        button.title(),
                        frame.size.width,
                    );
                }
                if phase == DownloadFailed {
                    assert!(
                        page.versions
                            .stringValue()
                            .to_string()
                            .contains(&long_version)
                    );
                    assert_eq!(
                        page.versions.toolTip().as_deref(),
                        Some(&*page.versions.stringValue())
                    );
                    assert!(page.detail.stringValue().to_string().contains(LONG_ERROR));
                    let detail = page.detail.frame();
                    assert!(
                        page.detail.cell().unwrap().cellSizeForBounds(detail).height
                            <= detail.size.height
                    );
                }
            }
            if NSApplication::sharedApplication(window.mtm()).isFullKeyboardAccessEnabled() {
                window.makeFirstResponder(Some(sidebar));
                for button in [&page.check, &page.download, &page.release] {
                    window.selectNextKeyView(None);
                    let responder: &NSResponder = button;
                    assert_eq!(window.firstResponder().as_deref(), Some(responder));
                }
                window.selectPreviousKeyView(None);
                let download: &NSResponder = &page.download;
                assert_eq!(window.firstResponder().as_deref(), Some(download));
            }
        }
    }
    let check: &NSResponder = &page.check;
    assert!(window.makeFirstResponder(Some(check)));
    assert_eq!(window.firstResponder().as_deref(), Some(check));
    page.render(&snapshot(Checking, false));
    assert_eq!(window.firstResponder().as_deref(), Some(sidebar));
    page.render(&snapshot(Downloading, true));
    let cancel: &NSResponder = &page.cancel;
    assert!(window.makeFirstResponder(Some(cancel)));
    page.render(&snapshot(Ready, false));
    assert_eq!(window.firstResponder().as_deref(), Some(sidebar));
    window.makeFirstResponder(Some(sidebar));
    window.setContentSize(default_size);
    window.setAppearance(original_appearance.as_deref());
    page.render(idle);
    println!(
        "workbench_update_actions: both appearances/sizes, long values, AppKit controls and focus transfer passed; Full Keyboard Access={}",
        NSApplication::sharedApplication(window.mtm()).isFullKeyboardAccessEnabled()
    );
}

impl Delegate {
    #[cfg(target_arch = "aarch64")]
    pub(in crate::app) fn verify_scheduled_update(&self) {
        scheduled::verify(self.mtm());
    }

    pub(in crate::app) fn verify_saved_conflict(&self, restore: impl FnOnce()) {
        {
            let mut update = self.ivars().update.borrow_mut();
            update.initialized = true;
            update.fixture_handoffs = Some(0);
            update.state = State::Ready(PreparedUpdate {
                staged: Staged::fixture("0.3.38"),
                download_id: None,
                refresh_error: None,
                install_error: None,
                progress: DownloadSnapshot::default(),
                auto_install: true,
            });
        }
        for _ in 0..2 {
            self.update_tick();
            let view = self.update_view_snapshot();
            assert_eq!(view.phase, UpdateViewPhase::Ready);
            assert!(view.auto_install);
            assert_eq!(view.reason, RetainedResult::Text.guidance());
            assert_eq!(self.ivars().update.borrow().fixture_handoffs, Some(0));
        }
        restore();
        // Reuse the original authorization. The empty fixture path rejects the
        // single attempt, so later timer ticks must not start another one.
        for _ in 0..3 {
            self.update_tick();
            assert_eq!(self.ivars().update.borrow().fixture_handoffs, Some(1));
            assert!(!self.update_view_snapshot().auto_install);
            assert!(self.ivars().update_commit.borrow().is_none());
            assert!(!self.ivars().quitting.get());
        }
    }

    pub(in crate::app) fn configure_cli_update_fixture(
        &self,
        defaults: Retained<NSUserDefaults>,
    ) -> Receiver<mpsc::Sender<app_update::Result<Staged>>> {
        let (downloads, receiver) = mpsc::channel();
        let mut update = self.ivars().update.borrow_mut();
        update.fixture_defaults = Some(defaults);
        update.initialized = false;
        update.workbench_fixture = Some(WorkbenchActions { downloads });
        update.fixture_handoffs = Some(0);
        receiver
    }

    pub(in crate::app) fn click_fixture_update_check(&self) {
        let snapshot = self.update_view_snapshot();
        let check = {
            let update = self.ivars().update.borrow();
            let page = update.page.as_ref().expect("mounted update page");
            assert!(!page.check.isHiddenOrHasHiddenAncestor());
            assert_eq!(
                page.check.window().as_deref(),
                self.ivars().window.get().map(|w| &**w)
            );
            page.render(&snapshot);
            if snapshot.phase == UpdateViewPhase::Idle {
                verify_workbench_actions(self.ivars().window.get().unwrap(), page, &snapshot);
            }
            assert!(page.check.isEnabled());
            page.check.clone()
        };
        if snapshot.phase == UpdateViewPhase::Idle {
            workbench_actions::verify(self.mtm());
        }
        unsafe { check.performClick(None) };
    }

    pub(in crate::app) fn begin_fixture_download(
        &self,
    ) -> (mpsc::Sender<app_update::Result<Staged>>, DownloadProgress) {
        let (started, start) = mpsc::channel();
        let (done, finish) = mpsc::channel::<app_update::Result<Staged>>();
        assert!(self.begin_update_download(true, move |_, progress| {
            started.send(progress.clone()).unwrap();
            finish
                .recv_timeout(Duration::from_secs(8))
                .unwrap()
                .map_err(|error| (error, UpdateFailure::Verification))
        }));
        assert!(!self.begin_update_download(true, |_, _| panic!("duplicate download")));
        (done, start.recv_timeout(Duration::from_secs(2)).unwrap())
    }

    pub(in crate::app) fn wait_for_fixture_update(&self, phase: UpdateViewPhase) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while self.update_view_snapshot().phase != phase {
            assert!(Instant::now() < deadline, "did not reach {phase:?}");
            self.update_tick();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    pub(in crate::app) fn verify_update_trace_field(&self, id: Option<&str>) {
        // Observe the mounted field without forcing another render.
        let update = self.ivars().update.borrow();
        let page = update.page.as_ref().unwrap();
        let field = &page.trace;
        if let Some(trace) = &update.trace {
            let expected = match trace.operation() {
                diagnostics::Operation::Check => "检查 Trace ID",
                diagnostics::Operation::Download => "下载 Trace ID",
                diagnostics::Operation::Install => "安装 Trace ID",
            };
            assert_eq!(page.trace_label.stringValue().to_string(), expected);
        }
        assert_eq!(field.isHidden(), id.is_none());
        assert_eq!(field.stringValue().to_string(), id.unwrap_or_default());
        assert!(field.isSelectable() && !field.isEditable());
        let frame = field.frame();
        assert!(frame.origin.y >= 0.);
        assert!(frame.origin.y + frame.size.height <= page.detail.frame().origin.y);
        assert!(field.cell().unwrap().cellSizeForBounds(frame).height <= frame.size.height);
    }

    pub(in crate::app) fn verify_invalid_update_location(&self, host: &NSView) {
        let update = self.ivars().update.borrow();
        let page = update.page.as_ref().unwrap();
        let title = page.status.stringValue();
        let detail = page.detail.stringValue().to_string();
        println!(
            "Invalid location: {title}, {detail}, download enabled={}",
            page.download.isEnabled()
        );
        trace_copy::verify(host, &page.trace);
        assert_eq!(title.to_string(), "无法检查更新");
        assert_eq!(detail, format!("重新检查失败：{UNSUPPORTED_LOCATION}"));
        assert!(page.versions.stringValue().to_string().contains("上次已知"));
        assert!(page.check.isEnabled());
        assert!(page.download.isHidden() && !page.download.isEnabled());
        drop(update);
        assert!(!self.begin_update_download(true, |_, _| Err((
            "不应发起下载",
            UpdateFailure::Preparation
        ))));
    }

    pub(in crate::app) fn verify_update_release_link(&self, visible: bool) {
        let (_, key_views) = self.build_update_page(rect(0., 0., 480., 360.));
        let update = self.ivars().update.borrow();
        let page = update.page.as_ref().unwrap();
        assert_eq!(page.release.isHidden(), !visible);
        assert_eq!(page.release.isEnabled(), visible);
        assert_eq!(page.release.title().to_string(), "查看发布页");
        assert_eq!(page.release.action(), Some(sel!(openReleasePage:)));
        let release: &NSView = &page.release;
        assert!(std::ptr::eq(&*key_views[4], release));
        assert!(page.check.isEnabled());
        assert!(!page.install.isEnabled());
    }

    pub(in crate::app) fn verify_update_progress_views(
        &self,
        version: &str,
        reject_refresh: impl FnOnce(),
    ) -> [String; 2] {
        let mtm = self.mtm();
        let menu = NSMenu::new(mtm);
        menu.setAutoenablesItems(false);
        let item = NSMenuItem::new(mtm);
        menu.addItem(&item);
        assert!(self.ivars().update_item.set(item.clone()).is_ok());
        self.ivars().context_menu_visible.set(true);

        let host = NSView::initWithFrame(NSView::alloc(mtm), rect(0., 0., 480., 360.));
        let (view, key_views) = self.build_update_page(host.bounds());
        host.addSubview(&view);
        let read = |assert_page: &dyn Fn(&page::Page)| {
            let update = self.ivars().update.borrow();
            assert_page(update.page.as_ref().unwrap());
        };
        read(&|page| {
            assert!(page.versions.stringValue().to_string().contains(version));
            assert!(page.download.isEnabled());
            assert!(!page.install.isEnabled());
            assert!(page.release.isHidden());
            assert_eq!(page.download.title().to_string(), "下载并重启");
            assert!(
                page.detail
                    .stringValue()
                    .to_string()
                    .contains("自动安装并重启")
            );
            let expected: [&NSView; 5] = [
                &page.check,
                &page.download,
                &page.install,
                &page.cancel,
                &page.release,
            ];
            assert!(
                key_views
                    .iter()
                    .zip(expected)
                    .all(|(a, b)| std::ptr::eq(&**a, b))
            );
        });
        assert!(self.take_staged_for_install(false).is_none());
        assert_eq!(self.quick_update_badge_title(), Some(ns_string!("有新版")));

        let begin = || {
            let (done, progress) = self.begin_fixture_download();
            assert_eq!(item.title().to_string(), "正在连接下载… · 1.2 KB");
            assert!(item.isEnabled());
            read(&|page| {
                assert_eq!(page.status.stringValue().to_string(), "正在连接下载…");
                assert_eq!(page.metrics.stringValue().to_string(), "更新包大小 1.2 KB");
                assert!(!page.progress.isHidden());
                assert_eq!(page.progress.doubleValue(), 0.);
                assert!(!page.install.isEnabled());
            });
            (done, progress)
        };
        let (done, progress) = begin();
        let busy = self.update_snapshot();
        assert_eq!(busy["state"], "downloading");
        assert_eq!(busy["trace"]["operation"], "download");
        assert_eq!(busy["busy"], true);
        assert_eq!(busy.as_object().unwrap().len(), 8);
        assert_eq!(
            busy["trace"]["trace_id"],
            self.update_view_snapshot().trace_id.unwrap().to_string()
        );

        progress.set_total(Some(5_000_000));
        progress.begin_attempt(diagnostics::DownloadRoute::Release);
        progress.received(2_100_000);
        self.update_tick();
        let started = item.title().to_string();
        assert_eq!(started, "下载中 42%");
        self.ivars().context_menu_visible.set(false);
        read(&|page| {
            assert_eq!(
                page.metrics.stringValue().to_string(),
                "已下载 2.1 MB · 42%"
            );
            assert_eq!(page.progress.doubleValue(), 42.);
        });
        view.removeFromSuperview();
        std::thread::sleep(Duration::from_millis(550));
        progress.received(3_250_000);
        self.update_tick();
        assert_eq!(item.title().to_string(), started);
        self.ivars().context_menu_visible.set(true);
        self.prepare_context_menu();
        let title = item.title().to_string();
        assert!(title.starts_with("下载中 65% · "));
        assert!(title.ends_with("/s"));
        assert_eq!(self.quick_update_badge_title(), Some(ns_string!("下载中")));
        let (reopened, _) = self.build_update_page(host.bounds());
        assert!(std::ptr::eq(&*reopened, &*view));
        host.addSubview(&reopened);
        read(&|page| {
            let metrics = page.metrics.stringValue().to_string();
            assert!(metrics.starts_with("已下载 3.2 MB · 65% · "), "{metrics}");
            assert!(metrics.ends_with("/s"));
            assert_eq!(page.progress.doubleValue(), 65.);
        });
        assert_eq!(self.update_snapshot(), busy);

        std::thread::sleep(Duration::from_secs(2));
        self.update_tick();
        assert_eq!(item.title().to_string(), "下载中 65%");
        read(&|page| {
            assert_eq!(
                page.metrics.stringValue().to_string(),
                "已下载 3.2 MB · 65%"
            );
            assert!(
                page.detail
                    .stringValue()
                    .to_string()
                    .starts_with("等待新的下载数据…")
            );
            assert!(!page.install.isEnabled());
        });
        progress.received(5_000_000);
        std::thread::sleep(DOWNLOAD_REFRESH);
        self.update_tick();
        assert_eq!(item.title().to_string(), "已收齐，等待传输确认…");
        read(&|page| {
            assert_eq!(page.progress.doubleValue(), 99.);
            assert_eq!(
                page.status.stringValue().to_string(),
                "已收齐，等待传输确认…"
            );
            assert!(!page.install.isEnabled());
        });
        assert!(!progress.finish_attempt(diagnostics::TransferOutcome::Received));
        progress.verifying();
        std::thread::sleep(DOWNLOAD_REFRESH);
        self.update_tick();
        let verifying = item.title().to_string();
        assert_eq!(verifying, "下载完成 100% · 正在校验并暂存…");
        assert_eq!(self.quick_update_badge_title(), Some(ns_string!("校验中")));
        read(&|page| {
            assert_eq!(page.status.stringValue().to_string(), "正在校验并暂存…");
            assert_eq!(page.progress.doubleValue(), 100.);
            assert!(!page.install.isEnabled());
        });
        assert_eq!(self.update_snapshot(), busy);
        assert!(self.take_staged_for_install(false).is_none());

        done.send(Err("合成夹具校验失败。")).unwrap();
        self.wait_for_fixture_update(UpdateViewPhase::DownloadFailed);
        assert_eq!(
            self.quick_update_badge_title(),
            Some(ns_string!("更新失败"))
        );
        assert!(item.title().to_string().starts_with("无法准备更新…"));
        assert!(item.isEnabled());
        let failed = self.update_snapshot();
        assert_eq!(failed["busy"], false);
        assert_eq!(failed["state"], "download_failed");
        assert_eq!(failed["reason"], "合成夹具校验失败。");
        assert_eq!(failed["trace"], busy["trace"]);
        self.verify_update_trace_field(failed["trace"]["trace_id"].as_str());
        read(&|page| {
            assert!(
                page.detail
                    .stringValue()
                    .to_string()
                    .starts_with("合成夹具校验失败。")
            );
            assert_eq!(page.download.title().to_string(), "重试并重启");
            assert!(page.download.isEnabled());
            assert!(page.cancel.isHidden());
            assert!(page.release.isEnabled());
            assert!(!page.install.isEnabled());
        });
        assert!(self.take_staged_for_install(false).is_none());

        let (done, retry) = begin();
        let retry_status = self.update_snapshot();
        assert_ne!(retry_status["trace"]["trace_id"], busy["trace"]["trace_id"]);
        self.verify_update_trace_field(retry_status["trace"]["trace_id"].as_str());
        let mut expected_retry = busy.clone();
        expected_retry["trace"]["trace_id"] = retry_status["trace"]["trace_id"].clone();
        retry.set_total(None);
        retry.begin_attempt(diagnostics::DownloadRoute::Release);
        retry.received(500);
        std::thread::sleep(Duration::from_millis(550));
        retry.received(1_500);
        self.update_tick();
        let unknown = item.title().to_string();
        assert!(unknown.starts_with("下载中 · 1.5 KB · 百分比不可用 · "));
        assert!(unknown.ends_with("/s"));
        assert_eq!(self.quick_update_badge_title(), Some(ns_string!("下载中")));
        read(&|page| {
            let metrics = page.metrics.stringValue().to_string();
            assert!(
                metrics.starts_with("已下载 1.5 KB · 总量未知 · "),
                "{metrics}"
            );
            assert!(metrics.ends_with("/s"));
            assert!(page.progress.isHidden());
            assert!(!page.install.isEnabled());
        });
        assert_eq!(self.update_snapshot(), expected_retry);
        assert!(item.isEnabled());
        assert!(!retry.finish_attempt(diagnostics::TransferOutcome::Received));
        retry.verifying();
        std::thread::sleep(DOWNLOAD_REFRESH);
        self.update_tick();
        read(&|page| {
            assert_eq!(page.status.stringValue().to_string(), "正在校验并暂存…");
            assert_eq!(
                page.metrics.stringValue().to_string(),
                "已下载 1.5 KB · 总量未知"
            );
            assert!(page.progress.isHidden());
            assert!(!page.install.isEnabled());
        });
        let cancel = self
            .ivars()
            .update
            .borrow()
            .page
            .as_ref()
            .unwrap()
            .cancel
            .clone();
        assert!(cancel.isEnabled() && !cancel.isHidden());
        unsafe { cancel.performClick(None) };
        assert!(!self.update_view_snapshot().auto_install);
        assert!(cancel.isHidden());
        done.send(Ok(Staged::fixture(version))).unwrap();
        self.wait_for_fixture_update(UpdateViewPhase::Ready);
        assert_eq!(self.quick_update_badge_title(), Some(ns_string!("可安装")));
        assert_eq!(self.update_snapshot()["state"], "ready_to_install");
        read(&|page| {
            assert_eq!(
                page.status.stringValue().to_string(),
                "更新已校验，可以安装"
            );
            assert!(page.install.isEnabled());
            assert!(!page.download.isEnabled());
        });
        assert_eq!(self.update_snapshot()["trace"], retry_status["trace"]);
        // Keep only the download ID before choosing the first button. Use the
        // production confirmation checks but no modal, installed app or helper.
        self.verify_update_trace_field(retry_status["trace"]["trace_id"].as_str());
        assert!(self.automatic_install_allowed().is_ok());
        for choice in [
            None,
            Some(NSAlertSecondButtonReturn),
            Some(NSAlertSecondButtonReturn),
            Some(NSAlertThirdButtonReturn),
        ] {
            if choice.is_some() {
                self.with_controller(|c| c.transcript = "synthetic unsaved result".into());
            }
            self.install_staged_with(
                false,
                |_, _, _, buttons| {
                    assert_eq!(buttons, ["查看听写", "稍后", "放弃并安装"]);
                    choice.expect("an idle install must not ask twice")
                },
                || {
                    assert_ne!(choice, Some(NSAlertSecondButtonReturn));
                    PathBuf::new() // Force a rejected handoff, never an installed path.
                },
            );
            let install = self.update_snapshot();
            assert_eq!(install["state"], "ready_to_install");
            assert_eq!(install["trace"]["operation"], "install");
            assert_ne!(
                install["trace"]["trace_id"],
                retry_status["trace"]["trace_id"]
            );
            self.verify_update_trace_field(install["trace"]["trace_id"].as_str());
        }
        reject_refresh();
        assert!(self.take_staged_for_install(true).is_none());
        let prepared = self
            .take_staged_for_install(false)
            .expect("staged installation gate");
        assert_eq!(prepared.staged.version, version);
        assert!(prepared.install_error.is_some());
        assert!(self.take_staged_for_install(false).is_none());
        assert!(self.ivars().update_commit.borrow().is_none());
        self.ivars().context_menu_visible.set(false);
        println!(
            "PASS detached AppKit update views: versions, bytes, speed, stall, reopen, unknown total, verifying, failure/retry, and staged-only installation gate"
        );
        [busy, retry_status].map(|value| value["trace"]["trace_id"].as_str().unwrap().to_owned())
    }
}
