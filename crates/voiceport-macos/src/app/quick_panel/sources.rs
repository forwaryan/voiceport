use super::*;
use crate::local_models::Catalog;

pub(super) struct SourceMenu {
    pub(super) menu: Retained<NSMenu>,
    pub(super) chosen: Cell<Option<String>>,
    source_id: String,
    language: String,
    catalog: Catalog,
    lock: Option<&'static str>,
    invalidated: Cell<bool>,
}

impl SourceMenu {
    pub(super) fn new(panel: &QuickPanel, d: &Delegate, c: &Controller) -> Self {
        let menu = NSMenu::new(d.mtm());
        menu.setAutoenablesItems(false);
        menu.setMinimumWidth(panel.disclosure.bounds().size.width);
        let lock = panel.source_lock.get();
        let mut has_alternative = false;
        let mut has_current = false;
        let entries = &c.catalog.entries;
        let mut labels: Vec<_> = entries
            .iter()
            .map(|entry| (entry.id.clone(), entry.title.clone()))
            .collect();
        file_transcription::disambiguate_source_titles(&mut labels);
        for (entry, (_, title)) in entries.iter().zip(labels) {
            let current = entry.id == c.source_id;
            let unavailable = source_unavailable(entry, &c.language);
            has_current |= current;
            has_alternative |= !current && unavailable.is_none();
            let title = match unavailable {
                Some(reason) => format!("{title} · {reason}"),
                None => title,
            };
            let item = d.menu_item(&title, sel!(chooseQuickSource:), "");
            item.setState(status_overlay::checked(current));
            item.setEnabled(lock.is_none() && unavailable.is_none());
            item.setToolTip(Some(&NSString::from_str(
                unavailable.or(lock).unwrap_or(&entry.detail),
            )));
            unsafe {
                item.setTarget(Some(&*panel.actions));
                item.setRepresentedObject(Some(&***NSString::from_str(&entry.id)));
            }
            menu.addItem(&item);
        }
        if !has_current {
            let item = d.menu_item("当前来源不可用", sel!(chooseQuickSource:), "");
            item.setEnabled(false);
            item.setState(status_overlay::checked(true));
            menu.insertItem_atIndex(&item, 0);
        }
        if let Some(notice) =
            lock.or((!has_alternative).then_some("没有其他可用来源，可添加转写方式。"))
        {
            menu.addItem(&NSMenuItem::separatorItem(d.mtm()));
            let item = d.menu_item(notice, sel!(chooseQuickSource:), "");
            item.setEnabled(false);
            menu.addItem(&item);
        }
        Self {
            menu,
            chosen: Cell::new(None),
            source_id: c.source_id.clone(),
            language: c.language.clone(),
            catalog: c.catalog.clone(),
            lock,
            invalidated: Cell::new(false),
        }
    }

    fn matches(&self, c: &Controller) -> bool {
        self.source_id == c.source_id && self.language == c.language && self.catalog == c.catalog
    }

    pub(super) fn choose(&self, sender: &NSMenuItem) {
        if !self.invalidated.get()
            && sender.isEnabled()
            && self
                .menu
                .itemArray()
                .iter()
                .any(|item| std::ptr::eq(&*item, sender))
            && let Some(id) = sender
                .representedObject()
                .and_then(|id| id.downcast::<NSString>().ok())
        {
            self.chosen.set(Some(id.to_string()));
        }
    }
}

impl QuickPanel {
    pub(super) fn cancel_source_menu(&self) {
        let menu = self.source_menu.borrow().as_ref().and_then(|surface| {
            if surface.invalidated.replace(true) {
                return None;
            }
            surface.chosen.set(None);
            Some(surface.menu.clone())
        });
        if let Some(menu) = menu {
            menu.cancelTracking();
        }
    }

    pub(super) fn refresh_source_menu(&self, c: &Controller, visible: bool) {
        let stale = self.source_menu.borrow().as_ref().is_some_and(|surface| {
            !visible || surface.lock != self.source_lock.get() || !surface.matches(c)
        });
        if stale {
            self.cancel_source_menu();
        }
    }
}

impl Delegate {
    pub(super) fn show_quick_sources(&self, panel: &QuickPanel) {
        let button = &panel.disclosure;
        if !panel.is_shown()
            || button.isHidden()
            || !button.isEnabled()
            || panel.source_menu.borrow().is_some()
        {
            return;
        }
        let Some(source_menu) = self
            .ivars()
            .controller
            .borrow()
            .as_ref()
            .map(|c| SourceMenu::new(panel, self, c))
        else {
            return;
        };
        let menu = source_menu.menu.clone();
        panel.source_menu.replace(Some(source_menu));
        button.setAccessibilityExpanded(true);
        let bounds = button.bounds();
        let x = if button.userInterfaceLayoutDirection()
            == NSUserInterfaceLayoutDirection::RightToLeft
        {
            bounds.max().x
        } else {
            bounds.min().x
        };
        let y = if button.isFlipped() {
            bounds.max().y
        } else {
            bounds.min().y
        };
        // No positioning item: AppKit anchors the top of the menu at the button's bottom edge.
        let picked =
            menu.popUpMenuPositioningItem_atLocation_inView(None, NSPoint::new(x, y), Some(button));
        button.setAccessibilityExpanded(false);
        let chosen = panel
            .source_menu
            .take()
            .filter(|surface| {
                // A selection may return before the next panel refresh sees the mutation.
                !surface.invalidated.get()
                    && self
                        .ivars()
                        .controller
                        .borrow()
                        .as_ref()
                        .is_some_and(|c| surface.matches(c))
            })
            .and_then(|surface| surface.chosen.into_inner());
        if picked
            && panel.is_shown()
            && !button.isHidden()
            && let Some(id) = chosen
        {
            self.apply_quick_source(&id);
        }
    }

    pub(super) fn apply_quick_source(&self, id: &str) {
        if self.quick_actions_unlocked()
            && self
                .ivars()
                .controller
                .borrow()
                .as_ref()
                .is_some_and(|c| c.source_id != id && can_select(c, id))
        {
            self.request_dictation_source(id);
        }
    }
}
