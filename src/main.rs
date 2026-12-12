mod display;
mod documents;
mod editor;
use documents::{Cmd, Documents};
mod journal;
mod runs;
mod stats;
pub mod trend;
mod ui;

use editor::{AliasCmd, Aliases, Editor};
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send, runtime::ProtocolObject, sel};
use objc2_app_kit::*;
use objc2_foundation::{
    MainThreadMarker, NSArray, NSNotification, NSObject, NSObjectProtocol, NSPoint, NSSize,
    NSString, NSTimer, ns_string,
};
use revmux_mac::profiles::Target;
use runs::Runs;
use std::{cell::RefCell, path::PathBuf};
use ui::*;

#[derive(Clone, Copy)]
enum Action {
    Home,
    Theme,
    Edit,
    History,
    Stats,
    Insights(stats::Cmd),
    TaskSummary,
    Texts,
    Library,
    Aliases,
    Alias(AliasCmd),
    UseAlias(usize, usize),
    Document(Cmd),
    ChooseDefault(usize),
    ToggleEvents,
    Journal,
    LogEnd,
    FilterLog(usize),
    Project,
    Global,
    Reload,
    Profile(usize),
    Copy,
    Save,
    Default,
    ChangeRunner(usize),
    AddAgent,
    RemoveAgent(usize),
    Lenses(usize),
    AllAgents,
    Inherit(usize),
    ShowAll,
    Expand(usize),
    Run(usize),
    Archive,
    Reveal,
    Artifact(&'static str),
    Advanced,
}

#[derive(Default)]
struct Storage {
    session: RefCell<Option<Session>>,
    actions: RefCell<Vec<Action>>,
}

define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = Storage]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}
    unsafe impl NSApplicationDelegate for Delegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn launched(&self, _: &NSNotification) {
            let mtm = self.mtm();
            let app = NSApplication::sharedApplication(mtm);
            app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
            menu(&app, self);
            apply_theme(&app);
            let mut session = Session::new(self);
            session.draw(self);
            session.window.makeKeyAndOrderFront(None);
            *self.ivars().session.borrow_mut() = Some(session);
            // The timer calls tick: on the main thread for the lifetime of this process.
            unsafe { NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                0.4, self, sel!(tick:), None, true
            ) };
            app.activate();
            self.with_session(|s| { s.window.makeFirstResponder(None); });
        }

        #[unsafe(method(applicationShouldTerminate:))]
        fn should_quit(&self, _: &NSApplication) -> NSApplicationTerminateReply {
            if self.can_close() { NSApplicationTerminateReply::TerminateNow }
            else { NSApplicationTerminateReply::TerminateCancel }
        }

        #[unsafe(method(applicationShouldTerminateAfterLastWindowClosed:))]
        fn quit_on_close(&self, _: &NSApplication) -> bool { true }
    }

    unsafe impl NSWindowDelegate for Delegate {
        #[unsafe(method(windowShouldClose:))]
        fn close(&self, _: &NSWindow) -> bool { self.can_close() }

        #[unsafe(method(windowDidResize:))]
        fn resize(&self, _: &NSNotification) {
            self.with_session(|s| {
                if !s.window.inLiveResize() { s.capture(); s.draw(self); }
            });
        }

        #[unsafe(method(windowDidEndLiveResize:))]
        fn resized(&self, _: &NSNotification) {
            self.with_session(|s| { s.capture(); s.draw(self); });
        }
    }

    unsafe impl NSTextDelegate for Delegate {
        #[unsafe(method(textDidChange:))]
        fn text_changed(&self,_:&NSNotification) {
            self.with_session(|s| if let Some(docs)=&mut s.docs { docs.edited(); });
        }
    }
    unsafe impl NSTextViewDelegate for Delegate {}

    impl Delegate {
        #[unsafe(method(clicked:))]
        fn clicked(&self, sender: &NSControl) {
            let action = self.actions().borrow().get(sender.tag() as usize).copied();
            if let Some(action) = action {
                let action=if let Some(picker)=sender.downcast_ref::<NSPopUpButton>() {
                    let Ok(index)=usize::try_from(picker.indexOfSelectedItem()) else {return;};
                    action.selected(index)
                } else if let Some(stages)=sender.downcast_ref::<NSSegmentedControl>() {
                    let Ok(index)=usize::try_from(stages.selectedSegment()) else { return; };
                    action.selected(index)
                } else {action};
                self.with_session(|s| s.act(self, action));
            }
        }

        #[unsafe(method(tick:))]
        fn tick(&self, _: &NSTimer) {
            self.with_session(|s| {
                let loaded=s.editor.finish(self.mtm());
                if loaded && let Some(root)=s.editor.project_archive(){s.runs.add_root(root);}
                if loaded && let Some(action)=s.open_after_save.take() && !s.editor.dirty(){
                    s.open_documents(self,action);
                    s.draw(self);
                    return;
                }
                let changed=s.runs.update();
                if let Some(docs)=&mut s.docs {
                    if docs.finish(self.mtm()) { s.draw(self); }
                    return;
                }
                if let Some(log)=&mut s.journal {
                    log.update();
                    if let Some(run)=s.runs.current() && log.sync_sources(run) {s.draw(self);}
                    return;
                }
                if s.page==Page::Aliases {
                    if loaded {s.aliases.finish(&s.editor);s.draw(self);}
                    else if !s.window.firstResponder().is_some_and(|v|v.downcast_ref::<NSTextView>().is_some()) && s.editor.update_models() {
                        s.capture(); s.draw(self);
                    }
                    return;
                }
                if s.page==Page::Edit
                    && !s.window.firstResponder().is_some_and(|v|v.downcast_ref::<NSTextView>().is_some())
                    && s.editor.update_models() {
                    s.capture(); s.draw(self);
                    return;
                }
                if loaded && matches!(s.page,Page::Home|Page::Edit) || changed && s.page!=Page::Edit {
                    s.remember_scroll();
                    s.draw(self);
                } else if s.page==Page::Edit && !s.editor.busy() { s.editor.indicate(); }
            });
        }

        #[unsafe(method(theme:))]
        fn theme(&self, item:&NSMenuItem) {
            objc2_foundation::NSUserDefaults::standardUserDefaults().setInteger_forKey(item.tag(),ns_string!("StudioTheme"));
            apply_theme(&NSApplication::sharedApplication(self.mtm()));
        }

        #[unsafe(method(saveProfile:))]
        fn save(&self, _: &NSMenuItem) {
            self.with_session(|s| match s.page { Page::Edit=>s.act(self,Action::Save),Page::Texts=>s.act(self,Action::Document(Cmd::Save)),Page::Aliases=>s.act(self,Action::Alias(AliasCmd::Save)),_=>() });
        }
    }
);

impl Action {
    fn selected(self, index: usize) -> Self {
        match self {
            Action::Profile(_) => Action::Profile(index),
            Action::UseAlias(slot, _) => Action::UseAlias(slot, index),
            Action::Alias(AliasCmd::Adopt(_)) => Action::Alias(AliasCmd::Adopt(index)),
            Action::ChooseDefault(_) => Action::ChooseDefault(index),
            Action::FilterLog(_) => Action::FilterLog(index),
            Action::Insights(cmd) => Action::Insights(cmd.selected(index)),
            Action::Document(Cmd::Kind(_)) => Action::Document(Cmd::Kind(index)),
            Action::Document(Cmd::Select(_)) => Action::Document(Cmd::Select(index)),
            Action::Document(Cmd::Field(_)) => Action::Document(Cmd::Field(index)),
            other => other,
        }
    }
}

impl Delegate {
    fn actions(&self) -> &RefCell<Vec<Action>> {
        &self.ivars().actions
    }

    // Modal dialogs run a nested AppKit event loop. Ignore timer and resize reentry.
    fn with_session(&self, f: impl FnOnce(&mut Session)) {
        if let Ok(mut slot) = self.ivars().session.try_borrow_mut()
            && let Some(session) = slot.as_mut()
        {
            f(session);
        }
    }

    fn can_close(&self) -> bool {
        let mut ok = false;
        self.with_session(|s| {
            if s.page == Page::Aliases {
                s.capture();
                ok = s.aliases.can_leave(self.mtm());
                if ok {
                    s.aliases = Aliases::default();
                    s.page = Page::Home;
                }
                return;
            }
            if let Some(docs) = &s.docs {
                ok = docs.can_leave(self.mtm());
                if ok {
                    s.docs = None;
                    s.page = Page::Edit;
                }
                return;
            }
            if s.editor.busy() && s.editor.draft.is_some() {
                alert(
                    self.mtm(),
                    "Идёт проверка профиля",
                    "Дождитесь результата перед закрытием.",
                )
                .runModal();
                return;
            }
            s.capture();
            ok = s.editor.confirm_discard(self.mtm());
            if ok {
                s.editor.draft = None;
            }
        });
        ok
    }
}

fn menu(app: &NSApplication, d: &Delegate) {
    let bar = NSMenu::new(d.mtm());
    for (title, items) in [
        (
            "RevMux Studio",
            vec![
                ("Скрыть RevMux Studio", sel!(hide:), "h"),
                ("Завершить RevMux Studio", sel!(terminate:), "q"),
            ],
        ),
        (
            "Файл",
            vec![
                ("Сохранить", sel!(saveProfile:), "s"),
                ("Закрыть окно", sel!(performClose:), "w"),
            ],
        ),
        (
            "Правка",
            vec![
                ("Отменить", sel!(undo:), "z"),
                ("Повторить", sel!(redo:), "Z"),
                ("Вырезать", sel!(cut:), "x"),
                ("Скопировать", sel!(copy:), "c"),
                ("Вставить", sel!(paste:), "v"),
                ("Выбрать всё", sel!(selectAll:), "a"),
            ],
        ),
    ] {
        let root = NSMenuItem::new(d.mtm());
        let submenu = NSMenu::initWithTitle(NSMenu::alloc(d.mtm()), &NSString::from_str(title));
        for (name, action, key) in items {
            // Each selector takes one sender, handled by the responder chain or our delegate.
            unsafe {
                let item = submenu.addItemWithTitle_action_keyEquivalent(
                    &NSString::from_str(name),
                    Some(action),
                    &NSString::from_str(key),
                );
                if key == "s" {
                    item.setTarget(Some(d));
                }
            }
        }
        bar.addItem(&root);
        root.setSubmenu(Some(&submenu));
    }
    let item = NSMenuItem::new(d.mtm());
    item.setTag(100);
    let theme = NSMenu::initWithTitle(NSMenu::alloc(d.mtm()), ns_string!("Вид"));
    for (i, label) in ["Как в системе", "Светлая тема", "Тёмная тема"]
        .iter()
        .enumerate()
    {
        let option = unsafe {
            theme.addItemWithTitle_action_keyEquivalent(
                &NSString::from_str(label),
                Some(sel!(theme:)),
                ns_string!(""),
            )
        };
        option.setTag(i as isize);
        unsafe { option.setTarget(Some(d)) };
    }
    bar.addItem(&item);
    item.setSubmenu(Some(&theme));
    app.setMainMenu(Some(&bar));
}

fn apply_theme(app: &NSApplication) {
    let mode = objc2_foundation::NSUserDefaults::standardUserDefaults()
        .integerForKey(ns_string!("StudioTheme"));
    let appearance = match mode {
        1 => NSAppearance::appearanceNamed(unsafe { NSAppearanceNameAqua }),
        2 => NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua }),
        _ => None,
    };
    app.setAppearance(appearance.as_deref());
    if let Some(menu) = app
        .mainMenu()
        .and_then(|bar| bar.itemWithTag(100))
        .and_then(|item| item.submenu())
    {
        for i in 0..3 {
            if let Some(item) = menu.itemAtIndex(i) {
                item.setState((i == mode) as isize);
            }
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum Page {
    Home,
    Edit,
    History,
    Run,
    Journal,
    Texts,
    Aliases,
    Stats,
}

struct Session {
    window: Id<NSWindow>,
    root: Id<NSView>,

    editor: Editor,
    runs: Runs,
    stats: stats::Screen,
    docs: Option<Documents>,
    open_after_save: Option<Action>,
    aliases: Aliases,
    from_library: bool,
    journal: Option<journal::Journal>,
    page: Page,
    back: Page,
    stats_back: Page,
    detail: Option<Id<NSView>>,
    offsets: [f64; 8],
}

impl Session {
    fn new(d: &Delegate) -> Self {
        let mtm = d.mtm();
        let frame = rect(0., 0., 744., 498.);
        // The delegate retains the window. Closing must not consume its retain count.
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                frame,
                NSWindowStyleMask::Titled
                    | NSWindowStyleMask::Closable
                    | NSWindowStyleMask::Miniaturizable
                    | NSWindowStyleMask::Resizable,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&NSString::from_str(concat!(
            "RevMux Studio ",
            env!("CARGO_PKG_VERSION")
        )));
        window.setContentMinSize(NSSize::new(660., 415.));
        let root = canvas(mtm, frame);
        window.setContentView(Some(&root));
        window.center();
        window.setFrameAutosaveName(ns_string!("RevMuxStudioOverview"));
        window.setDelegate(Some(ProtocolObject::from_ref(d)));
        let home = PathBuf::from(std::env::var_os("HOME").expect("macOS home directory"));
        let mut target = Target {
            cli: [
                PathBuf::from("/opt/homebrew/bin/revmux"),
                PathBuf::from("/usr/local/bin/revmux"),
                home.join(".local/bin/revmux"),
            ]
            .into_iter()
            .find(|p| p.is_file())
            .unwrap_or_else(|| "revmux".into()),
            config_dir: home.join(".config/revmux"),
            project: None,
        };
        let mut args = std::env::args_os().skip(1);
        let mut roots = Vec::new();
        while let Some(arg) = args.next() {
            if arg == "--config-dir"
                && let Some(dir) = args.next()
            {
                target.config_dir = std::path::absolute(&dir).unwrap_or_else(|_| dir.into());
            }
            if arg == "--tasks-dir"
                && let Some(dir) = args.next()
            {
                roots.push(std::path::absolute(&dir).unwrap_or_else(|_| dir.into()));
            }
        }
        let persist = roots.is_empty() && target.config_dir == home.join(".config/revmux");
        let editor = Editor::new(target);
        let runs = Runs::new(roots, home, persist);
        Self {
            window,
            root,

            editor,
            runs,
            stats: stats::Screen::default(),
            docs: None,
            open_after_save: None,
            aliases: Aliases::default(),
            from_library: false,
            journal: None,
            page: Page::Home,
            back: Page::Home,
            stats_back: Page::Home,
            detail: None,
            offsets: [0.; 8],
        }
    }

    fn remember_scroll(&mut self) {
        if let Some(detail) = &self.detail {
            self.offsets[self.page as usize] = detail.visibleRect().origin.y;
        }
    }

    fn capture(&mut self) {
        self.window.makeFirstResponder(None);
        if self.page == Page::Edit && !self.editor.busy() {
            self.editor.capture();
        }
        if self.page == Page::Aliases && !self.editor.busy() {
            self.aliases.capture(&self.editor);
        }
        self.remember_scroll();
    }

    fn open_documents(&mut self, d: &Delegate, action: Action) {
        if self.editor.busy() {
            return;
        }
        if self.editor.dirty() {
            let a = alert(
                d.mtm(),
                "Сохранить назначения перед переходом?",
                "Дальше будет использоваться сохранённая версия профиля.",
            );
            a.addButtonWithTitle(ns_string!("Сохранить и открыть"));
            a.addButtonWithTitle(ns_string!("Остаться"));
            a.addButtonWithTitle(ns_string!("Не сохранять"));
            match a.runModal() {
                v if v == NSAlertFirstButtonReturn => {
                    self.act(d, Action::Save);
                    self.open_after_save = self.editor.busy().then_some(action);
                    return;
                }
                v if v == NSAlertThirdButtonReturn => self.editor.discard_draft(),
                _ => return,
            }
        }
        if matches!(action, Action::Aliases) {
            self.aliases = Aliases::default();
            self.page = Page::Aliases;
            self.offsets[Page::Aliases as usize] = 0.;
            return;
        }
        self.from_library = matches!(action, Action::Library);
        let result = if self.from_library {
            self.editor.lenses(d.mtm())
        } else {
            self.editor.documents(d.mtm())
        };
        match result {
            Ok(docs) => {
                self.docs = Some(docs);
                self.page = Page::Texts;
            }
            Err(message) => {
                alert(d.mtm(), "Редактор текстов", &message).runModal();
            }
        }
    }

    fn act(&mut self, d: &Delegate, action: Action) {
        self.capture();
        let old = self.editor.draft.as_ref().map(|p| p.name.clone());
        match action {
            Action::Texts | Action::Library | Action::Aliases => self.open_documents(d, action),
            Action::Home if self.page == Page::Aliases => {
                if self.aliases.back(d.mtm()) {
                    self.page = Page::Home;
                }
                self.offsets[Page::Aliases as usize] = 0.;
            }
            Action::Alias(cmd) => {
                if let Err(e) = self.aliases.act(d.mtm(), &mut self.editor, cmd) {
                    alert(d.mtm(), "Проверьте алиас", &e).runModal();
                }
                self.offsets[Page::Aliases as usize] = 0.;
            }
            Action::ChangeRunner(_) if self.page == Page::Aliases => {}
            Action::Document(Cmd::Assign(index)) => {
                if let Some(docs) = self.docs.as_ref()
                    && let Some(name) = docs.lens_name(index)
                {
                    match self.editor.assign_lens(d.mtm(), docs.catalog(), &name) {
                        Ok(true) => {
                            self.docs = None;
                            self.page = Page::Edit;
                            self.offsets[Page::Edit as usize] = 0.;
                        }
                        Ok(false) => (),
                        Err(e) => {
                            alert(d.mtm(), "Назначение линзы", &e).runModal();
                        }
                    }
                }
            }
            Action::Document(cmd) => {
                if let Some(docs) = &mut self.docs
                    && let Err(message) = docs.act(d.mtm(), cmd)
                {
                    alert(d.mtm(), "Документ не изменён", &message).runModal();
                }
            }
            Action::Home if self.page == Page::Texts => {
                if !self.docs.as_mut().is_some_and(|docs| docs.back(d.mtm())) {
                    self.draw(d);
                    return;
                }
                if self.docs.take().is_some_and(|docs| docs.changed) {
                    let _ = self.editor.act(d.mtm(), Action::Reload);
                }
                self.page = if self.from_library {
                    Page::Home
                } else {
                    Page::Edit
                };
            }
            Action::Home => {
                self.page = if self.page == Page::Journal {
                    self.journal = None;
                    Page::Run
                } else if self.page == Page::Stats {
                    self.stats_back
                } else if self.page == Page::Run {
                    self.back
                } else {
                    Page::Home
                };
            }
            Action::Edit => {
                self.editor.resume();
                self.page = Page::Edit;
            }
            Action::Theme => {
                let app = NSApplication::sharedApplication(d.mtm());
                if let Some(menu) = app
                    .mainMenu()
                    .and_then(|bar| bar.itemWithTag(100))
                    .and_then(|item| item.submenu())
                {
                    menu.popUpMenuPositioningItem_atLocation_inView(
                        None,
                        NSPoint::new(self.root.bounds().size.width - 172., 76.),
                        Some(&self.root),
                    );
                }
            }
            Action::History => self.page = Page::History,
            Action::Stats | Action::TaskSummary => {
                self.stats_back = self.page;
                self.page = Page::Stats;
                self.offsets[Page::Stats as usize] = 0.;
                self.stats.open(self.runs.filter.clone());
                if matches!(action, Action::TaskSummary)
                    && let Some(r) = self.runs.current()
                {
                    self.stats.compare(r);
                }
            }
            Action::Insights(cmd) => {
                self.stats.act(cmd, d, &mut self.runs);
                self.offsets[Page::Stats as usize] = 0.;
            }
            Action::Journal => {
                if let Some(r) = self.runs.current() {
                    self.journal = Some(journal::Journal::new(d.mtm(), r));
                    self.page = Page::Journal;
                }
            }
            Action::FilterLog(i) => {
                if let Some(log) = &mut self.journal {
                    log.select(i);
                }
            }
            Action::LogEnd => {
                if let Some(log) = &self.journal {
                    log.end();
                }
                return;
            }
            Action::ToggleEvents => self.runs.events_open = !self.runs.events_open,
            Action::Run(i) => {
                self.runs.select(i);
                self.back = self.page;
                self.page = Page::Run;
                self.offsets[Page::Run as usize] = 0.;
            }
            Action::Archive => {
                if let Some(path) = choose_dir(
                    d.mtm(),
                    "Выберите каталог задач RevMux, например .revmux/tasks",
                ) {
                    self.runs.focus_archive(path);
                }
            }
            Action::ShowAll => self.runs.show_all(),
            Action::Reveal => self.runs.reveal(),
            Action::Artifact(file) => {
                if !self.runs.open(file) {
                    alert(
                        d.mtm(),
                        "Файл недоступен",
                        "Проверьте папку раунда в Finder.",
                    )
                    .runModal();
                }
            }
            _ => {
                if let Err(e) = self.editor.act(d.mtm(), action) {
                    alert(d.mtm(), "Изменения не применены", &e).runModal();
                }
                if old.as_ref() != self.editor.draft.as_ref().map(|p| &p.name) {
                    self.offsets[Page::Edit as usize] = 0.;
                }
            }
        }
        self.draw(d);
        if matches!(action, Action::Document(Cmd::Insert))
            && let Some(docs) = &self.docs
        {
            docs.focus();
        }
        if matches!(
            action,
            Action::AddAgent
                | Action::Expand(_)
                | Action::Advanced
                | Action::Document(Cmd::Assign(_))
        ) && let (Some(detail), Some(area)) = (&self.detail, self.editor.reveal())
        {
            detail.scrollRectToVisible(area);
        }
    }

    fn draw(&mut self, d: &Delegate) {
        d.actions().borrow_mut().clear();
        self.root.setSubviews(&NSArray::new());
        let parent = &self.root;
        let NSSize {
            width: w,
            height: h,
        } = parent.bounds().size;
        fill(
            parent,
            rect(0., 0., w, h),
            &NSColor::windowBackgroundColor(),
            0.,
        );
        let detail = match self.page {
            Page::Home => {
                self.editor.overview(parent, d, w);
                self.runs.list(parent, d, w, h, false)
            }
            Page::History => self.runs.list(parent, d, w, h, true),
            Page::Stats => self.stats.draw(
                &self.runs,
                parent,
                d,
                w,
                h,
                match self.stats_back {
                    Page::History => "История",
                    Page::Run => "К ревью",
                    _ => "Обзор",
                },
            ),
            Page::Texts => self.docs.as_mut().unwrap().draw(parent, d, w, h),
            Page::Journal => self.journal.as_ref().unwrap().draw(parent, d, w, h),
            Page::Run => self.runs.draw(parent, d, w, h, self.back == Page::History),
            Page::Edit => self.editor.draw(parent, d, w, h),
            Page::Aliases => self.aliases.draw(&self.editor, parent, d, w, h),
        };
        if matches!(self.page, Page::Edit | Page::Aliases) && self.editor.busy() {
            for view in [&**parent, &*detail] {
                for item in view.subviews() {
                    if let Some(control) = item.downcast_ref::<NSControl>()
                        && !matches!(
                            d.actions().borrow().get(control.tag() as usize),
                            Some(Action::Home)
                        )
                    {
                        control.setEnabled(false);
                    }
                }
            }
        }
        detail.scrollPoint(NSPoint::new(0., self.offsets[self.page as usize]));
        self.detail = Some(detail);
    }
}

fn main() {
    let mtm = MainThreadMarker::new().unwrap();
    let app = NSApplication::sharedApplication(mtm);
    let delegate: Id<Delegate> = unsafe {
        msg_send![
            super(Delegate::alloc(mtm).set_ivars(Storage::default())),
            init
        ]
    };
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    app.run();
}
