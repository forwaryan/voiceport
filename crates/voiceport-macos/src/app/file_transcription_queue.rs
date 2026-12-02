use super::*;
use objc2_foundation::{NSIndexSet, NSMutableIndexSet};

pub(super) struct QueueRows {
    owner: Weak<Delegate>,
    rows: RefCell<Vec<(String, &'static str)>>,
    replacing: Cell<bool>,
}

define_class!(
    #[unsafe(super = NSTableView)]
    #[thread_kind = MainThreadOnly]
    #[ivars = QueueRows]
    pub(super) struct Queue;
    unsafe impl NSObjectProtocol for Queue {}
    unsafe impl NSControlTextEditingDelegate for Queue {}

    unsafe impl NSTableViewDataSource for Queue {
        #[unsafe(method(numberOfRowsInTableView:))]
        fn number_of_rows(&self, _table: &NSTableView) -> isize {
            self.ivars().rows.borrow().len() as isize
        }
    }

    unsafe impl NSTableViewDelegate for Queue {
        #[unsafe(method_id(tableView:viewForTableColumn:row:))]
        fn view_for_row(
            &self,
            _table: &NSTableView,
            column: Option<&NSTableColumn>,
            index: isize,
        ) -> Option<Retained<NSView>> {
            let rows = self.ivars().rows.borrow();
            column
                .zip(rows.get(index as usize))
                .map(|(column, (file, status))| {
                    let name_column = *column.identifier() == *ns_string!("file");
                    let title = NSString::from_str(if name_column { file } else { status });
                    let cell = NSTableCellView::initWithFrame(
                        NSTableCellView::alloc(self.mtm()),
                        rect(0., 0., column.width(), 24.),
                    );
                    let label = NSTextField::labelWithString(&title, self.mtm());
                    label.setFrame(rect(5., 2., column.width() - 10., 20.));
                    label.setFont(Some(&NSFont::systemFontOfSize(12.)));
                    label.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
                    label.setMaximumNumberOfLines(1);
                    label.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
                    if name_column {
                        label.setToolTip(Some(&title));
                    }
                    cell.addSubview(&label);
                    unsafe { cell.setTextField(Some(&label)) };
                    cell.into_super()
                })
        }

        #[unsafe(method(tableViewSelectionDidChange:))]
        fn selection_changed(&self, _notification: &NSNotification) {
            if !self.ivars().replacing.get()
                && let Some(owner) = self.ivars().owner.load()
            {
                owner.select_file_batch_result();
            }
        }
    }
);

impl Queue {
    pub(super) fn new(owner: &Delegate, width: f64) -> Retained<Self> {
        let mtm = owner.mtm();
        let table = Self::alloc(mtm).set_ivars(QueueRows {
            owner: Weak::from_retained(&owner.retain()),
            rows: RefCell::default(),
            replacing: Cell::new(false),
        });
        let table: Retained<Self> =
            unsafe { msg_send![super(table), initWithFrame: rect(0., 0., width, 0.)] };
        table.setStyle(NSTableViewStyle::Plain);
        table.setRowSizeStyle(NSTableViewRowSizeStyle::Custom);
        table.setRowHeight(24.);
        table.setIntercellSpacing(NSSize::new(0., 0.));
        table.setUsesAlternatingRowBackgroundColors(true);
        table.setAllowsEmptySelection(false);
        table.setAllowsColumnReordering(false);
        table.setAllowsColumnResizing(false);
        table.setColumnAutoresizingStyle(NSTableViewColumnAutoresizingStyle::NoColumnAutoresizing);
        table.setAccessibilityIdentifier(Some(ns_string!("voiceport.file.queue")));
        table.setAccessibilityLabel(Some(ns_string!("转写队列")));
        for (id, title, width) in [("file", "文件", width - 86.), ("status", "状态", 68.)] {
            let column = NSTableColumn::initWithIdentifier(
                NSTableColumn::alloc(mtm),
                &NSString::from_str(id),
            );
            column.setTitle(&NSString::from_str(title));
            column.setWidth(width);
            column.setEditable(false);
            table.addTableColumn(&column);
        }
        unsafe {
            table.setDataSource(Some(ProtocolObject::from_ref(&*table)));
            table.setDelegate(Some(ProtocolObject::from_ref(&*table)));
        }
        table
    }

    pub(super) fn replace_files(&self, names: impl Iterator<Item = String>) {
        // AppKit can notify synchronously while the controller is borrowed.
        self.ivars().replacing.set(true);
        self.ivars()
            .rows
            .replace(names.map(|name| (name, "待转写")).collect());
        self.reloadData();
        if self.numberOfRows() > 0 {
            self.selectRowIndexes_byExtendingSelection(&NSIndexSet::indexSetWithIndex(0), false);
            self.scrollRowToVisible(0);
        }
        self.ivars().replacing.set(false);
    }

    pub(super) fn update_statuses(&self, statuses: impl Iterator<Item = &'static str>) {
        let changed = NSMutableIndexSet::new();
        for (index, ((_, label), status)) in self
            .ivars()
            .rows
            .borrow_mut()
            .iter_mut()
            .zip(statuses)
            .enumerate()
        {
            if *label != status {
                *label = status;
                changed.addIndex(index);
            }
        }
        if changed.count() > 0 {
            self.reloadDataForRowIndexes_columnIndexes(&changed, &NSIndexSet::indexSetWithIndex(1));
        }
    }
}
