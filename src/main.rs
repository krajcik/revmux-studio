mod editor;
mod runs;
mod ui;

use editor::Editor;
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
    Edit,
    History,
    ChooseDefault(usize),
    ToggleEvents,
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

    impl Delegate {
        #[unsafe(method(clicked:))]
        fn clicked(&self, sender: &NSControl) {
            let action = self.actions().borrow().get(sender.tag() as usize).copied();
            if let Some(action) = action {
                let action=if let Some(picker)=sender.downcast_ref::<NSPopUpButton>() {
                    let index=picker.indexOfSelectedItem() as usize;
                    match action {Action::Profile(_)=>Action::Profile(index),Action::ChooseDefault(_)=>Action::ChooseDefault(index),other=>other}
                } else {action};
                self.with_session(|s| s.act(self, action));
            }
        }

        #[unsafe(method(tick:))]
        fn tick(&self, _: &NSTimer) {
            self.with_session(|s| {
                let loaded=s.editor.finish(self.mtm());
                if loaded && let Some(root)=s.editor.project_archive(){s.runs.add_root(root);}
                let changed=s.runs.update();
                if loaded && matches!(s.page,Page::Home|Page::Edit) || changed && s.page!=Page::Edit {
                    s.remember_scroll();
                    s.draw(self);
                } else if s.page==Page::Edit && !s.editor.busy() { s.editor.indicate(); }
            });
        }

        #[unsafe(method(saveProfile:))]
        fn save(&self, _: &NSMenuItem) {
            self.with_session(|s| if s.page==Page::Edit { s.act(self, Action::Save); });
        }
    }
);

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
                ("Сохранить профиль", sel!(saveProfile:), "s"),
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
    app.setMainMenu(Some(&bar));
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum Page {
    Home,
    Edit,
    History,
    Run,
}

struct Session {
    window: Id<NSWindow>,
    root: Id<NSView>,

    editor: Editor,
    runs: Runs,
    page: Page,
    back: Page,
    detail: Option<Id<NSView>>,
    offsets: [f64; 4],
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
        window.setTitle(ns_string!("RevMux Studio"));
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
        let editor = Editor::new(target);
        let runs = Runs::new(roots);
        Self {
            window,
            root,

            editor,
            runs,
            page: Page::Home,
            back: Page::Home,
            detail: None,
            offsets: [0.; 4],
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
        self.remember_scroll();
    }

    fn act(&mut self, d: &Delegate, action: Action) {
        self.capture();
        let old = self.editor.draft.as_ref().map(|p| p.name.clone());
        match action {
            Action::Home => {
                self.page = if self.page == Page::Run {
                    self.back
                } else {
                    Page::Home
                };
            }
            Action::Edit => {
                self.editor.resume();
                self.page = Page::Edit;
            }
            Action::History => self.page = Page::History,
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
        if matches!(
            action,
            Action::AddAgent | Action::Expand(_) | Action::Advanced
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
            Page::Run => self.runs.draw(parent, d, w, h, self.back == Page::History),
            Page::Edit => self.editor.draw(parent, d, w, h),
        };
        if self.page == Page::Edit && self.editor.busy() {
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
