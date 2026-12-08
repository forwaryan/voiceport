use super::*;

impl Delegate {
    pub(super) fn show_quick_microphones(&self, sender: &NSButton) {
        let Some(panel) = self.ivars().quick_panel.get().filter(|p| p.is_shown()) else {
            return;
        };
        if !std::ptr::eq(&*panel.device_caption, sender)
            || !sender.isEnabled()
            || !self.quick_actions_unlocked()
            || panel.device_menu.borrow().is_some()
        {
            return;
        }
        let selected = {
            let slot = self.ivars().controller.borrow();
            let Some(c) = slot.as_ref().filter(|c| !c.busy() && !c.audio_input_busy()) else {
                return;
            };
            c.microphone_uid.clone()
        };
        let menu = NSMenu::new(self.mtm());
        menu.setAutoenablesItems(false);
        let item = |title: &str, uid: Option<&str>| {
            let item = self.menu_item(title, sel!(chooseQuickMicrophone:), "");
            let represented = uid.map(NSString::from_str);
            unsafe {
                item.setTarget(Some(&*panel.actions));
                item.setRepresentedObject(represented.as_deref().map(|value| &***value));
            }
            item.setState(status_overlay::checked(uid == selected.as_deref()));
            menu.addItem(&item);
        };
        item("跟随系统输入", None);
        if let Some(devices) = self.ivars().menu_device.borrow().choices(Instant::now()) {
            for device in devices {
                item(&device.label(), Some(&device.uid));
            }
        } else {
            let unavailable = self.menu_item("设备列表待确认", sel!(chooseQuickMicrophone:), "");
            unavailable.setEnabled(false);
            menu.addItem(&unavailable);
        }
        panel.device_menu.replace(Some(menu.clone()));
        menu.popUpMenuPositioningItem_atLocation_inView(None, NSPoint::new(0., 0.), Some(sender));
        panel.device_menu.take();
    }

    pub(super) fn choose_quick_microphone(&self, sender: &NSMenuItem) {
        let Some(panel) = self.ivars().quick_panel.get().filter(|p| p.is_shown()) else {
            return;
        };
        if !sender.isEnabled()
            || !self.quick_actions_unlocked()
            || !microphone::selection_allowed(self)
            || !panel.device_menu.borrow().as_ref().is_some_and(|menu| {
                menu.itemArray()
                    .iter()
                    .any(|item| std::ptr::eq(&*item, sender))
            })
        {
            return;
        }
        let uid = match sender.representedObject() {
            Some(value) => {
                let Ok(value) = value.downcast::<NSString>() else {
                    return;
                };
                let uid = value.to_string();
                if !self
                    .ivars()
                    .menu_device
                    .borrow()
                    .choices(Instant::now())
                    .is_some_and(|devices| devices.iter().any(|device| device.uid == uid))
                {
                    return;
                }
                Some(uid)
            }
            None => None,
        };
        self.with_controller(|c| {
            if !c.busy() && !c.audio_input_busy() {
                microphone::set_preference(c, uid);
            }
        });
        self.refresh();
    }
}
