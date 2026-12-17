//! Confirmed update operations for the local App control socket.
use super::*;
use serde_json::{Value, json};
use voiceport_control::UpdateRequest;

impl Delegate {
    pub(in crate::app) fn control_update(&self, request: UpdateRequest) -> Response {
        let disabled = test_build::active() || crate::acceptance::current().is_some();
        let failure = |code, message| {
            let mut response = Response::error(code, message);
            response.data = self.control_update_plan(disabled);
            response
        };
        match request {
            UpdateRequest::Plan | UpdateRequest::AutoCheck { enabled: None } => {
                return Response::ok(self.control_update_plan(disabled));
            }
            _ if disabled => {
                return failure("unsupported", app_update::TEST_BUILD_UPDATES_DISABLED);
            }
            _ if self.ivars().quitting.get() => return failure("busy", "The App is quitting."),
            _ => {}
        }
        match request {
            UpdateRequest::AutoCheck {
                enabled: Some(enabled),
            } => {
                if !self.control_update_location_supported() {
                    return failure("unsupported", UNSUPPORTED_LOCATION);
                }
                if enabled != self.control_auto_check() {
                    self.save_automatic_update(enabled);
                }
            }
            UpdateRequest::Download { check_id } => {
                if !self.control_update_location_supported() {
                    return failure("unsupported", UNSUPPORTED_LOCATION);
                }
                let update = self.ivars().update.borrow();
                if let Some((_, reason)) = update.state.busy() {
                    drop(update);
                    return failure("busy", reason);
                }
                let matches_offer = matches!(&update.state, State::Offered(offer)
                    if offer.check_id == Some(check_id) && offer.refresh_error.is_none());
                drop(update);
                if !matches_offer {
                    return failure(
                        "not_found",
                        "Check again and use the current update plan's check ID.",
                    );
                }
                if !self.start_update_download(false)
                    || !matches!(
                        self.ivars().update.borrow().state,
                        State::Downloading { .. }
                    )
                {
                    return failure(
                        "update_download_failed",
                        "Could not start the update download.",
                    );
                }
            }
            UpdateRequest::CancelAutoInstall { download_id } => {
                let matches_download = match &self.ivars().update.borrow().state {
                    State::Downloading { offer, .. } => offer.download_id == Some(download_id),
                    State::Ready(prepared) => prepared.download_id == Some(download_id),
                    _ => false,
                };
                if !matches_download {
                    return failure("not_found", "The active download does not match this ID.");
                }
                self.cancel_auto_install();
            }
            UpdateRequest::Install {
                download_id,
                confirm,
            } => {
                return self.control_install_update(download_id, confirm);
            }
            _ => unreachable!("queries return earlier"),
        }
        Response::ok(self.control_update_plan(disabled))
    }

    fn control_update_location_supported(&self) -> bool {
        #[cfg(debug_assertions)]
        if let Some(fixture) = &self.ivars().update.borrow().fixture {
            return app_update::checkable_installation(&fixture.installed, &fixture.home);
        }
        let (installed, home) = location();
        app_update::checkable_installation(&installed, &home)
    }

    fn control_auto_check(&self) -> bool {
        let update = self.ivars().update.borrow();
        if update.initialized {
            update.automatic
        } else {
            self.update_defaults(&update)
                .boolForKey(&NSString::from_str(AUTO_UPDATE_PREF))
        }
    }

    fn control_update_plan(&self, disabled: bool) -> Value {
        let supported = !disabled && self.control_update_location_supported();
        let automatic = !disabled && self.control_auto_check();
        let update = self.ivars().update.borrow();
        let (check, download, version, auto_install, plan_state, reason) = match &update.state {
            State::Offered(offer) => (
                offer.check_id,
                offer.download_id,
                Some(offer.candidate.version.clone()),
                false,
                if offer.refresh_error.is_some() {
                    "refresh_required"
                } else {
                    "available"
                },
                offer.refresh_error,
            ),
            State::Downloading {
                offer,
                auto_install,
                ..
            } => (
                offer.check_id,
                offer.download_id,
                Some(offer.candidate.version.clone()),
                *auto_install,
                "downloading",
                None,
            ),
            State::Ready(prepared) => (
                None,
                prepared.download_id,
                Some(prepared.staged.version.clone()),
                prepared.auto_install,
                "ready_to_install",
                prepared.install_error.or(prepared.refresh_error),
            ),
            _ => (None, None, None, false, "no_plan", None),
        };
        let mut data = update.status_snapshot(self.ivars().quitting.get());
        drop(update);
        let restart_blocked = (plan_state == "ready_to_install")
            .then(|| self.automatic_install_allowed().err())
            .flatten();
        data["plan"] = json!({
            "state": if supported { plan_state } else { "unsupported" },
            "check_id": check, "download_id": download, "version": version,
            "auto_install_pending": auto_install, "reason": reason,
            "restart_blocked": restart_blocked,
        });
        data["automatic_checks"] = json!({"enabled": automatic, "supported": supported});
        data
    }

    fn control_install_update(&self, id: TraceId, confirm: bool) -> Response {
        let failure = |code, message| {
            let mut response = Response::error(code, message);
            response.data = self.control_update_plan(false);
            response
        };
        if !confirm {
            return failure(
                "confirmation_required",
                "Confirm this verified download with --confirm-restart.",
            );
        }
        if !self.control_update_location_supported() {
            return failure("unsupported", UNSUPPORTED_LOCATION);
        }
        let update = self.ivars().update.borrow();
        let ready = match &update.state {
            State::Ready(prepared) if prepared.download_id == Some(id) => {
                Some(prepared.auto_install)
            }
            _ => None,
        };
        drop(update);
        match ready {
            None => {
                return failure(
                    "not_found",
                    "No verified update is ready under this download ID.",
                );
            }
            Some(true) => {
                return failure(
                    "busy",
                    "This download already has automatic installation enabled.",
                );
            }
            Some(false) => {}
        }
        if let Err(reason) = self.automatic_install_allowed() {
            return failure("busy", reason);
        }
        let Some(mut prepared) = self.take_staged_for_install(false) else {
            return failure("busy", "The staged update is no longer ready.");
        };
        let trace = Arc::new(diagnostics::Trace::install(
            self.ivars().update.borrow().journal.clone(),
            &prepared.staged.version,
            prepared.download_id,
        ));
        self.ivars().update.borrow_mut().trace = Some(Arc::clone(&trace));
        match prepared
            .staged
            .handoff(&self.install_handoff_path(), Some(&trace))
        {
            Ok(commit) => {
                *self.ivars().update_commit.borrow_mut() = Some(commit);
                // Allow the control server to publish this receipt before AppKit exits.
                self.ivars()
                    .cli_quit_at
                    .set(Some(Instant::now() + Duration::from_millis(300)));
                self.ivars().quitting.set(true);
                Response::ok(json!({
                    "state": "restart_requested", "download_id": id, "version": prepared.staged.version,
                    "trace": { "operation": trace.operation(), "trace_id": trace.id(), "write_failed": trace.write_failed() },
                }))
            }
            Err(error) => {
                prepared.install_error = Some(error);
                self.ivars().update.borrow_mut().state = State::Ready(prepared);
                self.refresh_update_views();
                failure("update_install_failed", error)
            }
        }
    }
}
