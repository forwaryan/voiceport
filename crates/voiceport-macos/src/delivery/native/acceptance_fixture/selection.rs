use super::*;
use crate::delivery::Selection;

const ORIGINAL: &str = "左🙂周三开会右";
const RANGE: TextRange = TextRange {
    location: 3,
    length: 4,
};

fn editor() -> Fixture {
    let fixture = Fixture::missing_field(false, false);
    fixture.show_field(true);
    fixture.edit(ORIGINAL, RANGE);
    fixture
}

fn preview() -> Selection {
    let mut selection = Selection::capture(Default::default()).unwrap();
    assert_eq!(selection.original(), "周三开会");
    assert!(selection.preview("把周三改成周五。"));
    assert_eq!(selection.result(), Some("周五开会"));
    selection
}

#[test]
fn selection_preview_and_guarded_replace() {
    {
        let fixture = editor();
        let mut selection = Selection::capture(Default::default()).unwrap();
        assert!(selection.confirm().is_err());
        assert_eq!(fixture.readback().1, 0);
        let mut selection = preview();
        assert!(!selection.preview("把周三改成周一"));
        assert_eq!(fixture.readback().1, 0);
        selection.confirm().unwrap();
        assert!(selection.poll().unwrap());
        assert!(selection.confirm().is_err());
        assert_eq!(fixture.readback().0, "左🙂周五开会右");
        assert_eq!(fixture.readback().1, 1);
        assert_eq!(fixture.readback().2, "untouched fixture clipboard");
    }
    {
        let fixture = editor();
        drop(preview());
        assert_eq!(fixture.readback().1, 0);
        let selection = preview();
        let mut copied = String::new();
        assert!(selection.copy(|text| {
            copied.push_str(text);
            true
        }));
        assert_eq!(copied, "周五开会");
        assert_eq!(fixture.readback().1, 0);
    }
    for change in [
        "field",
        "window",
        "selection",
        "body",
        "app",
        "launch",
        "input",
        "disabled",
        "unsupported",
    ] {
        let fixture = editor();
        let mut selection = preview();
        match change {
            "field" => fixture.change_focus(),
            "window" => fixture.other_window(true),
            "selection" => fixture.edit(
                ORIGINAL,
                TextRange {
                    location: 3,
                    length: 2,
                },
            ),
            "body" => fixture.edit("甲🙂周三开会右", RANGE),
            "input" => Fixture::observe_unmatched_key(),
            _ => STATE.with_borrow_mut(|slot| {
                let state = slot.as_mut().unwrap();
                match change {
                    "app" => state.bundle = "com.example.Second",
                    "launch" => state.launch += 1.,
                    "disabled" => state.read_only = true,
                    "unsupported" => state.unreadable = Some("AXSelectedText"),
                    _ => unreachable!(),
                }
            }),
        }
        assert!(selection.confirm().is_err(), "{change}");
        assert!(selection.confirm().is_err());
        assert_eq!(selection.result(), Some("周五开会"));
        assert_eq!(fixture.readback().1, 0);
        assert_eq!(fixture.readback().2, "untouched fixture clipboard");
    }
    {
        let fixture = editor();
        fixture.drop_post(1);
        let mut selection = preview();
        selection.confirm().unwrap();
        assert!(!selection.poll().unwrap());
        assert!(selection.confirm().is_err());
        assert_eq!(fixture.readback().1, 1);
        assert_eq!(fixture.readback().0, ORIGINAL);
    }
    {
        let fixture = editor();
        fixture.edit(
            ORIGINAL,
            TextRange {
                location: 3,
                length: 0,
            },
        );
        assert!(Selection::capture(Default::default()).is_err());
        fixture.edit(ORIGINAL, RANGE);
        let mut selection = Selection::capture(Default::default()).unwrap();
        assert!(!selection.preview("润色一下"));
        assert!(!selection.preview("把周三改成周五"));
        assert!(selection.confirm().is_err());
        assert_eq!(fixture.readback().1, 0);
    }
}

#[test]
fn selection_rechecks_focus_and_range_after_final_selected_text_read() {
    for change in ["same text at another offset", "different focus"] {
        let fixture = editor();
        fixture.edit("左🙂周三开会周三开会右", RANGE);
        let mut selection = preview();
        STATE.with_borrow_mut(|slot| {
            let state = slot.as_mut().unwrap();
            // OwnedSpan checks ownership, then NativeTarget checks before and immediately at submission.
            state.on_selected_read = Some((
                state.body_reads + 3,
                if change == "different focus" {
                    |state| state.focus = OTHER_COMPOSER
                } else {
                    |state| {
                        state.selection = TextRange {
                            location: 7,
                            length: 4,
                        }
                    }
                },
            ));
        });
        assert!(selection.confirm().is_err(), "{change}");
        assert_eq!(fixture.readback().1, 0);
        assert_eq!(fixture.readback().0, "左🙂周三开会周三开会右");
        assert_eq!(selection.result(), Some("周五开会"));
    }
}

#[test]
fn selection_cannot_close_while_waiting_for_readback() {
    let fixture = editor();
    fixture.drop_post(1);
    let mut selection = preview();
    assert!(selection.can_close());
    selection.confirm().unwrap();
    assert!(!selection.can_close());
    assert!(!selection.poll().unwrap());
    assert!(!selection.can_close());
    assert_eq!(selection.result(), Some("周五开会"));
    fixture.change_focus();
    assert!(selection.poll().is_err());
    assert!(selection.can_close());
    assert_eq!(selection.result(), Some("周五开会"));
    assert_eq!(fixture.readback().1, 1);
    assert_eq!(fixture.readback().0, ORIGINAL);
}
