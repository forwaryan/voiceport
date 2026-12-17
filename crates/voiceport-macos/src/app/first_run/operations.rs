//! CLI receipts for first-run checks started and operated in the native panel.
use super::*;
use crate::shortcut::ShortcutMode;
use serde_json::{Value, json};
use std::cell::RefCell;
use voiceport_control::{FirstRunCheck, trace::TraceId};

#[derive(Default)]
pub(super) struct Checks(RefCell<[Option<Attempt>; 2]>);

struct Attempt {
    id: TraceId,
    source_id: String,
    language: String,
    state: State,
}

enum State {
    Waiting {
        source: SessionSource,
        mode: ShortcutMode,
        expires: Instant,
    },
    Running(u64),
    Finished {
        generation: Option<u64>,
        outcome: &'static str,
    },
}

fn index(check: FirstRunCheck) -> usize {
    match check {
        FirstRunCheck::Trial => 0,
        FirstRunCheck::Practice => 1,
    }
}

impl Attempt {
    fn snapshot(&self, c: &Controller, check: FirstRunCheck) -> Value {
        let (state, generation) = match self.state {
            State::Waiting { .. } => ("awaiting_native_start", None),
            State::Running(generation) => (control::phase(c.state.phase), Some(generation)),
            State::Finished {
                generation,
                outcome,
            } => (outcome, generation),
        };
        json!({"operation": self.id, "check": check, "state": state, "generation": generation,
        "source": self.source_id, "language": if self.language.is_empty() { "auto" } else { &self.language },
        "destination": "on_device", "scope": "native_first_run_panel",
        "text_available_in_panel": state == "passed" && generation == Some(c.state.generation())
            && c.first_run_trial().is_some_and(|text| !text.trim().is_empty()),
        "next": match (&self.state, check) {
            (State::Waiting { .. }, FirstRunCheck::Trial) => Some("click_trial_then_stop_in_self_check_panel"),
            (State::Waiting { .. }, FirstRunCheck::Practice) => Some("focus_practice_control_and_press_space"),
            _ => None,
        }})
    }
}

impl Checks {
    pub(super) fn sync(&self, c: &Controller) {
        for attempt in self.0.borrow_mut().iter_mut().flatten() {
            let done = match attempt.state {
                State::Waiting { expires, .. } if Instant::now() >= expires => {
                    Some((None, "expired"))
                }
                State::Running(generation)
                    if !c.state.accepts(generation) || c.first_run_trial().is_none() =>
                {
                    Some((Some(generation), "cancelled"))
                }
                State::Running(generation) if c.state.can_start() && !c.audio_input_busy() => {
                    let outcome = match c.state.phase {
                        Phase::Ready
                            if c.first_run_trial()
                                .is_some_and(|text| !text.trim().is_empty()) =>
                        {
                            "passed"
                        }
                        Phase::Ready => "empty",
                        Phase::Failed => "failed",
                        _ => "cancelled",
                    };
                    Some((Some(generation), outcome))
                }
                _ => None,
            };
            if let Some((generation, outcome)) = done {
                attempt.state = State::Finished {
                    generation,
                    outcome,
                };
            }
        }
    }

    // A native action can claim only the matching, still-current plan.
    pub(super) fn allow_native_start(
        &self,
        c: &Controller,
        check: FirstRunCheck,
        current_mode: ShortcutMode,
    ) -> bool {
        self.sync(c);
        let mut slots = self.0.borrow_mut();
        if let Some(other) = slots[1 - index(check)]
            .as_mut()
            .filter(|a| matches!(a.state, State::Waiting { .. }))
        {
            other.state = State::Finished {
                generation: None,
                outcome: "cancelled",
            };
        }
        let Some(attempt) = slots[index(check)].as_mut() else {
            return true;
        };
        let State::Waiting {
            ref source, mode, ..
        } = attempt.state
        else {
            return true;
        };
        if attempt.source_id == c.source_id
            && attempt.language == c.language
            && c.catalog.snapshot(&c.source_id).as_ref() == Ok(source)
            && (check == FirstRunCheck::Trial || mode == current_mode)
        {
            return true;
        }
        attempt.state = State::Finished {
            generation: None,
            outcome: "configuration_changed",
        };
        false
    }

    pub(super) fn native_started(&self, c: &Controller, check: FirstRunCheck) {
        if let Some(attempt) = self.0.borrow_mut()[index(check)]
            .as_mut()
            .filter(|a| matches!(a.state, State::Waiting { .. }))
        {
            attempt.state = if c.first_run_trial().is_some() {
                State::Running(c.state.generation())
            } else {
                State::Finished {
                    generation: None,
                    outcome: "failed",
                }
            };
        }
    }

    pub(super) fn cancel(&self, c: &Controller) {
        self.sync(c);
        for attempt in self.0.borrow_mut().iter_mut().flatten() {
            let generation = match attempt.state {
                State::Waiting { .. } => None,
                State::Running(generation) => Some(generation),
                State::Finished { .. } => continue,
            };
            attempt.state = State::Finished {
                generation,
                outcome: "cancelled",
            };
        }
    }

    pub(super) fn snapshot(
        &self,
        c: &Controller,
        check: FirstRunCheck,
        id: Option<TraceId>,
    ) -> Option<Value> {
        self.sync(c);
        self.0.borrow()[index(check)]
            .as_ref()
            .filter(|a| id.is_none_or(|id| a.id == id))
            .map(|a| a.snapshot(c, check))
    }
}

impl Delegate {
    pub(in crate::app) fn start_first_run_check(&self, check: FirstRunCheck) -> Response {
        let unlocked = self.trial_unlocked() && !self.file_sheet_open();
        let mut response =
            Response::error("busy", "The App is not ready to start a first-run check.");
        self.with_controller(|c| {
            if !unlocked || c.busy() || c.discovering() || c.audio_input_busy() {
                return;
            }
            let microphone = c.capture_permission_status().0;
            if microphone != "authorized" {
                response = Response::error(
                    "permission_required",
                    "Grant microphone access in the App's self-check panel.",
                );
                response.data = json!({"next": "first-run open permissions"});
                return;
            }
            if trial_action(c, microphone, unlocked) != TrialAction::Start {
                response = Response::error(
                    "invalid_state",
                    "Select an available local source that supports the current language.",
                );
                response.data = json!({"next": "app open sources"});
                return;
            }
            let Ok(source @ SessionSource::Local(_)) = c.catalog.snapshot(&c.source_id) else {
                return;
            };
            let panel = self.ivars().first_run.get_or_init(|| Panel::new(self));
            panel.checks.sync(c);
            let mut slots = panel.checks.0.borrow_mut();
            if slots
                .iter()
                .flatten()
                .any(|attempt| matches!(attempt.state, State::Waiting { .. } | State::Running(_)))
            {
                response.data = json!({
                    "trial": slots[0].as_ref().map(|a| a.snapshot(c, FirstRunCheck::Trial)),
                    "practice": slots[1].as_ref().map(|a| a.snapshot(c, FirstRunCheck::Practice)),
                });
                return;
            }
            let attempt = Attempt {
                id: TraceId::new_v4(),
                source_id: c.source_id.clone(),
                language: c.language.clone(),
                state: State::Waiting {
                    source,
                    mode: self.ivars().shortcut_mode.get(),
                    expires: Instant::now() + Duration::from_secs(300),
                },
            };
            response = Response::ok(attempt.snapshot(c, check));
            slots[index(check)] = Some(attempt);
        });
        if response.error.is_none() {
            self.show_first_run_checks();
        }
        response
    }

    pub(in crate::app) fn first_run_check_result(
        &self,
        c: &Controller,
        check: FirstRunCheck,
        operation: TraceId,
    ) -> Response {
        self.ivars()
            .first_run
            .get()
            .and_then(|panel| panel.checks.snapshot(c, check, Some(operation)))
            .map_or_else(
                || {
                    Response::error(
                        "not_found",
                        "No retained first-run check matches this operation.",
                    )
                },
                Response::ok,
            )
    }
}
