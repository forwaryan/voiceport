//! Resolve AX focus and classify its ancestry using bounded metadata reads.
use super::*;
use core_foundation::array::{
    CFArrayContainsValue, CFArrayGetCount, CFArrayGetTypeID, CFArrayGetValueAtIndex,
};
use std::collections::VecDeque;

// QQ's raw tree includes wrapper nodes omitted by compact accessibility tools.
// Keep a separate node bound and wall-clock budget; never accept partial scans.
const MAX_NODES: usize = 1_024;
const MAX_DEPTH: usize = 32;
const SEARCH_BUDGET: Duration = Duration::from_millis(200);

trait Tree {
    type Node;
    fn same(&self, left: &Self::Node, right: &Self::Node) -> bool;
    fn focused(&self, node: &Self::Node) -> Result<bool, Failure>;
    fn children(&self, node: &Self::Node) -> Result<Vec<Self::Node>, Failure>;
    fn within_budget(&self) -> bool;
}

/// A complete bounded scan is required: choosing the first editable field or
/// the first focused flag could adopt a different field in a partial AX tree.
fn search<T: Tree>(tree: &T, root: T::Node) -> Result<Option<T::Node>, Failure> {
    let mut pending = VecDeque::from([(root, 0)]);
    let mut visited = Vec::new();
    let mut focused_index = None;
    while let Some((node, depth)) = pending.pop_front() {
        if !tree.within_budget() {
            return Err(Failure::Focus);
        }
        if visited.iter().any(|other| tree.same(&node, other)) {
            continue;
        }
        if visited.len() >= MAX_NODES {
            return Err(Failure::Focus);
        }
        // The focused window itself is not the text receiver. Its descendants
        // must explicitly identify focus, independently of their editable role.
        if depth > 0 && tree.focused(&node)? {
            if focused_index.is_some() {
                return Err(Failure::Focus);
            }
            focused_index = Some(visited.len());
        }
        let children = tree.children(&node)?;
        if (depth >= MAX_DEPTH && !children.is_empty())
            || pending.len() + children.len() > MAX_NODES
        {
            return Err(Failure::Focus);
        }
        pending.extend(children.into_iter().map(|child| (child, depth + 1)));
        visited.push(node);
    }
    match focused_index {
        Some(index) if tree.within_budget() && tree.focused(&visited[index])? => {
            Ok(Some(visited.swap_remove(index)))
        }
        Some(_) => Err(Failure::Focus),
        None => Ok(None),
    }
}

struct NativeTree {
    deadline: Instant,
}
impl NativeTree {
    fn attribute(&self, element: CFTypeRef, name: &str) -> Result<OwnedCf, i32> {
        #[cfg(test)]
        if let Some(result) = acceptance_fixture::attribute(element, name) {
            return result;
        }
        self.bounded_read(
            |timeout| unsafe { AXUIElementSetMessagingTimeout(element, timeout) },
            || attribute(element, name),
        )
    }

    fn bounded_read<T>(
        &self,
        set_timeout: impl Fn(f32) -> i32,
        read: impl FnOnce() -> Result<T, i32>,
    ) -> Result<T, i32> {
        const CANNOT_COMPLETE: i32 = -25204;
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(CANNOT_COMPLETE);
        }
        // AX timeouts are per handle. Resolved fields use the process default
        // outside bounded reads, including when reused for writes and readback.
        let timeout = remaining.min(Duration::from_millis(50)).as_secs_f32();
        if set_timeout(timeout) != 0 {
            return Err(CANNOT_COMPLETE);
        }
        let result = read();
        let reset = set_timeout(0.0);
        if reset != 0 || !self.within_budget() {
            return Err(CANNOT_COMPLETE);
        }
        result
    }
    fn application_attribute<T>(
        &self,
        key: &str,
        set_timeout: impl Fn(f32) -> i32,
        read: impl FnOnce(&str) -> Result<T, i32>,
    ) -> Result<T, Failure> {
        // Local budget and timeout setup/reset failures also report -25204.
        // Only classify an actual AX reply after the bounded read succeeds.
        self.bounded_read(set_timeout, || Ok(read(key)))
            .map_err(Failure::FocusRead)?
            .map_err(|status| application_attribute_error(key, status))
    }
    fn window(&self, application: &OwnedCf) -> Result<OwnedCf, Failure> {
        let window = self.application_attribute(
            "AXFocusedWindow",
            |timeout| unsafe { AXUIElementSetMessagingTimeout(application.0, timeout) },
            |key| attribute(application.0, key),
        )?;
        if unsafe { CFGetTypeID(window.0) != AXUIElementGetTypeID() } {
            return Err(Failure::Focus);
        }
        Ok(window)
    }
}
impl Tree for NativeTree {
    type Node = OwnedCf;
    fn same(&self, left: &OwnedCf, right: &OwnedCf) -> bool {
        unsafe { CFEqual(left.0, right.0) != 0 }
    }
    fn focused(&self, node: &OwnedCf) -> Result<bool, Failure> {
        match self.attribute(node.0, "AXFocused") {
            Ok(value) if unsafe { CFGetTypeID(value.0) == CFBooleanGetTypeID() } => {
                Ok(unsafe { CFEqual(value.0, kCFBooleanTrue.cast()) != 0 })
            }
            Err(AX_UNSUPPORTED | AX_NO_VALUE) => Ok(false),
            _ => Err(Failure::Focus),
        }
    }
    fn children(&self, node: &OwnedCf) -> Result<Vec<OwnedCf>, Failure> {
        let children = match self.attribute(node.0, "AXChildren") {
            Ok(children) => children,
            Err(AX_UNSUPPORTED | AX_NO_VALUE) => return Ok(Vec::new()),
            Err(_) => return Err(Failure::Focus),
        };
        if unsafe { CFGetTypeID(children.0) != CFArrayGetTypeID() } {
            return Err(Failure::Focus);
        }
        let count = unsafe { CFArrayGetCount(children.0.cast()) };
        if count < 0 || count as usize > MAX_NODES {
            return Err(Failure::Focus);
        }
        (0..count)
            .map(|index| {
                let value = unsafe { CFArrayGetValueAtIndex(children.0.cast(), index) };
                if value.is_null() {
                    return Err(Failure::Focus);
                }
                let valid = unsafe { CFGetTypeID(value) == AXUIElementGetTypeID() };
                #[cfg(test)]
                let valid = valid
                    || (acceptance_fixture::active() && acceptance_fixture::owned_handle(value));
                if !valid {
                    return Err(Failure::Focus);
                }
                // Array entries are borrowed. Retain before the array drops.
                unsafe { core_foundation::base::CFRetain(value) };
                OwnedCf::new(value).ok_or(Failure::Focus)
            })
            .collect()
    }
    fn within_budget(&self) -> bool {
        Instant::now() < self.deadline
    }
}

/// Match the Lexical empty-paragraph structure, not an arbitrary newline.
pub(super) fn empty_mf_paragraph(field: &OwnedCf) -> bool {
    let tree = NativeTree {
        deadline: Instant::now() + SEARCH_BUDGET,
    };
    // Require positive evidence on the same bound field. An unavailable
    // attribute is not evidence of an empty accessibility node.
    let Ok(children) = tree.attribute(field.0, "AXChildren") else {
        return false;
    };
    let paragraph = unsafe {
        if CFGetTypeID(children.0) != CFArrayGetTypeID() || CFArrayGetCount(children.0.cast()) != 1
        {
            return false;
        }
        let child = CFArrayGetValueAtIndex(children.0.cast(), 0);
        if child.is_null() {
            return false;
        }
        #[cfg(test)]
        let fixture = acceptance_fixture::active();
        #[cfg(not(test))]
        let fixture = false;
        if !fixture && CFGetTypeID(child) != AXUIElementGetTypeID() {
            return false;
        }
        OwnedCf(core_foundation::base::CFRetain(child))
    };
    let Ok(classes) = tree.attribute(paragraph.0, "AXDOMClassList") else {
        return false;
    };
    let marker = CFString::new("chat-input-paragraph");
    let has_marker = unsafe {
        CFGetTypeID(classes.0) == CFArrayGetTypeID()
            && CFArrayContainsValue(
                classes.0.cast(),
                CFRange {
                    location: 0,
                    length: CFArrayGetCount(classes.0.cast()),
                },
                marker.as_CFTypeRef(),
            ) != 0
    };
    has_marker
        && tree
            .attribute(paragraph.0, "AXChildren")
            .is_ok_and(|children| unsafe {
                CFGetTypeID(children.0) == CFArrayGetTypeID()
                    && CFArrayGetCount(children.0.cast()) == 0
            })
}

fn missing_application_focus(status: i32) -> bool {
    matches!(status, AX_NO_VALUE | AX_UNSUPPORTED | -25208)
}

pub(super) struct Resolved {
    pub element: OwnedCf,
    pub source: &'static str,
}

pub(super) fn resolve(
    pid: libc::pid_t,
    shortcut: Option<&overlay_focus::ShortcutFocus>,
    expected_window: Option<&OwnedCf>,
) -> Result<Resolved, Failure> {
    let tree = NativeTree {
        deadline: Instant::now() + SEARCH_BUDGET,
    };
    #[cfg(test)]
    if let Some(direct) = acceptance_fixture::application_element(pid, "AXFocusedUIElement") {
        return match direct {
            Err(Failure::FocusRead(status)) if missing_application_focus(status) => resolve_window(
                &tree,
                || application_window(pid),
                status,
                shortcut,
                expected_window,
            ),
            other => other.map(|element| Resolved {
                element,
                source: "application",
            }),
        };
    }
    let application =
        OwnedCf::new(unsafe { AXUIElementCreateApplication(pid) }).ok_or(Failure::Focus)?;
    let missing = match tree.application_attribute(
        "AXFocusedUIElement",
        |timeout| unsafe { AXUIElementSetMessagingTimeout(application.0, timeout) },
        |key| attribute(application.0, key),
    ) {
        Ok(element) => {
            if unsafe { CFGetTypeID(element.0) != AXUIElementGetTypeID() } {
                return Err(Failure::Focus);
            }
            return Ok(Resolved {
                element,
                source: "application",
            });
        }
        Err(Failure::FocusRead(status)) if missing_application_focus(status) => status,
        Err(error) => return Err(error),
    };
    resolve_window(
        &tree,
        || tree.window(&application),
        missing,
        shortcut,
        expected_window,
    )
}

fn resolve_window(
    tree: &NativeTree,
    read_window: impl Fn() -> Result<OwnedCf, Failure>,
    missing: i32,
    shortcut: Option<&overlay_focus::ShortcutFocus>,
    expected_window: Option<&OwnedCf>,
) -> Result<Resolved, Failure> {
    let original = read_window()?;
    // Preparation and paste also have their own fixed window, including when
    // no shortcut pin exists. Never turn its replacement into missing focus.
    if expected_window.is_some_and(|expected| !tree.same(expected, &original)) {
        return Err(Failure::FocusElementChanged);
    }
    // A completed empty scan still fixes the window for preparation or paste.
    // Retain it even if the second window read is temporarily unavailable.
    if let Some(pin) = shortcut {
        pin.bind_window(&original)?;
    }
    let element =
        search_window(tree, &original, read_window)?.ok_or(Failure::FocusRead(missing))?;
    Ok(Resolved {
        element,
        source: "window_focused_descendant",
    })
}

pub(super) fn observe_descendant(
    window: &OwnedCf,
    deadline: Instant,
    read_window: impl FnOnce() -> Result<OwnedCf, Failure>,
) -> Result<Option<OwnedCf>, Failure> {
    search_window(&NativeTree { deadline }, window, read_window)
}

fn search_window(
    tree: &NativeTree,
    window: &OwnedCf,
    read_window: impl FnOnce() -> Result<OwnedCf, Failure>,
) -> Result<Option<OwnedCf>, Failure> {
    let retained = OwnedCf(unsafe { core_foundation::base::CFRetain(window.0) });
    let found = search(tree, retained)?;
    let current = read_window()?;
    if !tree.same(window, &current) {
        return Err(Failure::FocusElementChanged);
    }
    Ok(found)
}

// Web-backed inputs can advertise AX setters that acknowledge a write without
// applying it to the editor. Classify the field before choosing a write path.
pub(super) fn web_content(element: &OwnedCf) -> Result<bool, Failure> {
    #[cfg(test)]
    if let Some(web) = acceptance_fixture::web_content(element.0) {
        return Ok(web);
    }
    let tree = NativeTree {
        deadline: Instant::now() + SEARCH_BUDGET,
    };
    web_ancestor(
        element,
        |node| {
            tree.attribute(node.0, "AXRole")
                .map_err(|_| Failure::Role)?
                .string(100)
                .ok_or(Failure::Role)
        },
        |node| {
            tree.attribute(node.0, "AXParent")
                .ok()
                .filter(|parent| unsafe { CFGetTypeID(parent.0) == AXUIElementGetTypeID() })
        },
    )
}

fn web_ancestor<Node>(
    element: &Node,
    role: impl Fn(&Node) -> Result<String, Failure>,
    parent: impl Fn(&Node) -> Option<Node>,
) -> Result<bool, Failure> {
    let mut ancestor = None;
    for depth in 0..=MAX_DEPTH {
        let node = ancestor.as_ref().unwrap_or(element);
        match role(node)?.as_str() {
            "AXWebArea" => return Ok(true),
            "AXWindow" | "AXApplication" => return Ok(false),
            _ if depth == MAX_DEPTH => break,
            _ => ancestor = Some(parent(node).ok_or(Failure::Focus)?),
        }
    }
    // An unfinished walk cannot establish that AX setters are safe to use.
    Err(Failure::Focus)
}

/// AX positions use screen points with a top-left origin. Missing geometry is
/// diagnostic null, never a reason to guess a field or reject valid delivery.
pub(super) fn bounds(element: &OwnedCf) -> serde_json::Value {
    let tree = NativeTree {
        deadline: Instant::now() + SEARCH_BUDGET,
    };
    bounds_rect(|key| tree.attribute(element.0, key).ok()).map_or(serde_json::Value::Null, |rect| {
        geometry(
            rect.origin.x,
            rect.origin.y,
            rect.size.width,
            rect.size.height,
        )
    })
}

pub(super) fn bounds_rect(
    mut read: impl FnMut(&str) -> Option<OwnedCf>,
) -> Option<core_graphics::geometry::CGRect> {
    use core_graphics::geometry::{CGPoint, CGRect, CGSize};
    let position = read("AXPosition")?;
    let size = read("AXSize")?;
    let mut point = CGPoint::new(0.0, 0.0);
    let mut dimensions = CGSize::new(0.0, 0.0);
    let valid = unsafe {
        CFGetTypeID(position.0) == AXValueGetTypeID()
            && CFGetTypeID(size.0) == AXValueGetTypeID()
            && AXValueGetType(position.0) == 1
            && AXValueGetType(size.0) == 2
            && AXValueGetValue(position.0, 1, (&mut point as *mut CGPoint).cast())
            && AXValueGetValue(size.0, 2, (&mut dimensions as *mut CGSize).cast())
    };
    (valid && valid_geometry(point.x, point.y, dimensions.width, dimensions.height))
        .then(|| CGRect::new(&point, &dimensions))
}

fn valid_geometry(x: f64, y: f64, width: f64, height: f64) -> bool {
    [x, y, width, height].into_iter().all(f64::is_finite) && width > 0.0 && height > 0.0
}

fn geometry(x: f64, y: f64, width: f64, height: f64) -> serde_json::Value {
    if !valid_geometry(x, y, width, height) {
        return serde_json::Value::Null;
    }
    serde_json::json!({
        "x": x, "y": y, "width": width, "height": height,
        "coordinateSpace": "screen_points_top_left",
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    struct Fixture {
        children: Vec<Vec<usize>>,
        focused: Vec<usize>,
        fail_at: Option<usize>,
        budget: bool,
        focus_reads: Cell<usize>,
        blur_on_recheck: bool,
    }
    impl Tree for Fixture {
        type Node = usize;
        fn same(&self, a: &usize, b: &usize) -> bool {
            a == b
        }
        fn focused(&self, node: &usize) -> Result<bool, Failure> {
            let reads = self.focus_reads.get();
            self.focus_reads.set(reads + 1);
            if self.fail_at == Some(*node) {
                Err(Failure::Focus)
            } else {
                Ok(self.focused.contains(node)
                    && !(self.blur_on_recheck && reads >= self.children.len() - 1))
            }
        }
        fn children(&self, node: &usize) -> Result<Vec<usize>, Failure> {
            Ok(self.children[*node].clone())
        }
        fn within_budget(&self) -> bool {
            self.budget
        }
    }
    fn fixture(children: Vec<Vec<usize>>, focused: Vec<usize>) -> Fixture {
        Fixture {
            children,
            focused,
            fail_at: None,
            budget: true,
            focus_reads: Cell::new(0),
            blur_on_recheck: false,
        }
    }
    #[test]
    fn qq_missing_application_focus_uses_only_explicit_descendant_focus() {
        // Search field comes before composer; an editable role alone is no proof.
        let tree = fixture(vec![vec![1, 2], vec![], vec![]], vec![2]);
        assert_eq!(search(&tree, 0), Ok(Some(2)));
        let tree = fixture(vec![vec![1, 2], vec![], vec![]], vec![]);
        assert_eq!(search(&tree, 0), Ok(None));
    }
    #[test]
    fn window_focus_is_not_a_text_receiver_and_multiple_flags_fail_closed() {
        let tree = fixture(vec![vec![1], vec![]], vec![0]);
        assert_eq!(search(&tree, 0), Ok(None));
        let tree = fixture(vec![vec![1, 2], vec![], vec![]], vec![1, 2]);
        assert_eq!(search(&tree, 0), Err(Failure::Focus));
    }
    #[test]
    fn shared_nodes_and_cycles_do_not_duplicate_or_recurse_forever() {
        let tree = fixture(vec![vec![1, 2], vec![2], vec![0]], vec![2]);
        assert_eq!(search(&tree, 0), Ok(Some(2)));
    }
    #[test]
    fn partial_trees_errors_expired_budget_and_lost_focus_are_rejected() {
        let mut tree = fixture(vec![vec![1, 2], vec![], vec![]], vec![1]);
        tree.fail_at = Some(2);
        assert_eq!(search(&tree, 0), Err(Failure::Focus));
        tree.fail_at = None;
        tree.budget = false;
        assert_eq!(search(&tree, 0), Err(Failure::Focus));
        tree.budget = true;
        tree.focus_reads.set(0);
        tree.blur_on_recheck = true;
        assert_eq!(search(&tree, 0), Err(Failure::Focus));
    }
    #[test]
    fn complete_qq_sized_tree_and_exact_node_limit_are_supported() {
        // The observed QQ raw tree contains 462 nodes, including native wrappers.
        for count in [462, MAX_NODES] {
            let mut children = vec![vec![]; count];
            children[0] = (1..count).collect();
            let tree = fixture(children, vec![count - 1]);
            assert_eq!(search(&tree, 0), Ok(Some(count - 1)));
        }
    }
    #[test]
    fn wide_and_deep_partial_scans_never_accept_an_early_candidate() {
        let mut wide = vec![vec![]; MAX_NODES + 2];
        wide[0] = (1..wide.len()).collect();
        assert_eq!(search(&fixture(wide, vec![1]), 0), Err(Failure::Focus));
        let mut deep = vec![vec![]; MAX_DEPTH + 3];
        for i in 0..deep.len() - 1 {
            deep[i].push(i + 1);
        }
        assert_eq!(search(&fixture(deep, vec![1]), 0), Err(Failure::Focus));
    }

    fn web_roles(roles: &[&str]) -> Result<bool, Failure> {
        web_ancestor(
            &0,
            |&index| Ok(roles[index].to_owned()),
            |&index| (index + 1 < roles.len()).then_some(index + 1),
        )
    }

    #[test]
    fn deep_web_editor_is_classified_before_writing() {
        let mut roles = vec!["AXGroup"; 18];
        roles[0] = "AXTextArea";
        roles[17] = "AXWebArea";
        assert_eq!(web_roles(&roles), Ok(true));
    }

    #[test]
    fn native_root_and_incomplete_web_ancestry_are_distinct() {
        assert_eq!(web_roles(&["AXTextArea", "AXWindow"]), Ok(false));
        assert_eq!(web_roles(&["AXTextArea", "AXApplication"]), Ok(false));
        assert_eq!(web_roles(&["AXTextArea"]), Err(Failure::Focus));
        let mut roles = vec!["AXGroup"; MAX_DEPTH + 2];
        roles[0] = "AXTextArea";
        roles[MAX_DEPTH + 1] = "AXWebArea";
        assert_eq!(web_roles(&roles), Err(Failure::Focus));
        roles[MAX_DEPTH] = "AXWebArea";
        assert_eq!(web_roles(&roles), Ok(true));
    }

    #[test]
    fn missing_parent_in_the_middle_of_web_ancestry_stops_classification() {
        let mut roles = vec!["AXGroup"; 19];
        roles[0] = "AXTextArea";
        assert_eq!(web_roles(&roles), Err(Failure::Focus));
        roles.push("AXWebArea");
        assert_eq!(web_roles(&roles), Ok(true));
    }

    #[test]
    fn bounded_reads_restore_the_default_timeout_after_success_or_failure() {
        for response in [Ok(()), Err(AX_NO_VALUE), Err(-25204)] {
            let tree = NativeTree {
                deadline: Instant::now() + SEARCH_BUDGET,
            };
            let timeout = Cell::new(0.0);
            let result = tree.bounded_read(
                |seconds| {
                    timeout.set(seconds);
                    0
                },
                || {
                    let seconds = timeout.get();
                    assert!(seconds > 0.0 && seconds <= 0.05);
                    response
                },
            );
            assert_eq!(result, response);
            assert_eq!(timeout.get(), 0.0);
        }
    }

    #[test]
    fn a_failed_timeout_reset_rejects_the_bounded_read() {
        let tree = NativeTree {
            deadline: Instant::now() + SEARCH_BUDGET,
        };
        let result =
            tree.bounded_read(|seconds| if seconds == 0.0 { -25202 } else { 0 }, || Ok(()));
        assert_eq!(result, Err(-25204));
    }

    #[test]
    fn geometry_keeps_negative_monitor_origins_and_rejects_invalid_frames() {
        let frame = geometry(-600.0, -100.0, 572.0, 119.0);
        assert_eq!(frame["x"], -600.0);
        assert_eq!(frame["coordinateSpace"], "screen_points_top_left");
        for frame in [
            geometry(0.0, 0.0, 0.0, 119.0),
            geometry(0.0, 0.0, 572.0, -1.0),
            geometry(f64::NAN, 0.0, 572.0, 119.0),
            geometry(0.0, f64::INFINITY, 572.0, 119.0),
        ] {
            assert!(frame.is_null());
        }
    }
    #[test]
    fn expired_native_budget_returns_before_sending_an_ax_message() {
        let tree = NativeTree {
            deadline: Instant::now(),
        };
        assert!(matches!(
            tree.attribute(ptr::null(), "AXFocusedUIElement"),
            Err(-25204)
        ));
    }
    #[test]
    fn only_a_direct_focused_element_reply_identifies_a_transient_read() {
        let tree = NativeTree {
            deadline: Instant::now() + SEARCH_BUDGET,
        };
        let element = "AXFocusedUIElement";
        let reply = |_: &str| Err::<(), _>(-25204);
        let other: Result<(), Failure> = Err(Failure::FocusRead(-25204));
        assert_eq!(
            tree.application_attribute(element, |_| 0, reply),
            Err(Failure::FocusedElementUnresponsive)
        );
        assert_eq!(
            tree.application_attribute("AXFocusedWindow", |_| 0, reply),
            other
        );
        assert_eq!(
            tree.application_attribute(element, |_| -25202, |_| panic!("setup failed")),
            other
        );
        assert_eq!(
            tree.application_attribute(element, |t| if t == 0.0 { -25202 } else { 0 }, reply),
            other
        );
        let expired = NativeTree {
            deadline: Instant::now(),
        };
        assert_eq!(
            expired.application_attribute(element, |_| 0, |_| panic!("expired")),
            other
        );
    }

    #[test]
    fn permission_and_transport_errors_never_trigger_tree_search() {
        for status in [-25204, -25211, -25202, 0] {
            assert!(!missing_application_focus(status));
        }
        for status in [AX_NO_VALUE, AX_UNSUPPORTED, -25208] {
            assert!(missing_application_focus(status));
        }
    }
}
