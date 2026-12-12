use crate::{Action, Delegate};
use objc2::{MainThreadOnly, define_class, msg_send, rc::Retained, sel};
use objc2_app_kit::*;
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize, NSString};
use std::path::PathBuf;

pub type Id<T> = Retained<T>;

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    struct Canvas;
    impl Canvas {
        #[unsafe(method(isFlipped))]
        fn flipped(&self) -> bool { true }
    }
);

pub fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w.max(0.), h.max(0.)))
}

pub fn canvas(mtm: MainThreadMarker, frame: NSRect) -> Id<NSView> {
    // Canvas inherits NSView's designated initializer and adds no state.
    let view: Id<Canvas> = unsafe { msg_send![Canvas::alloc(mtm), initWithFrame: frame] };
    view.into_super()
}

pub fn scroll(parent: &NSView, frame: NSRect, height: f64) -> Id<NSView> {
    let mtm = parent.mtm();
    let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), frame);
    scroll.setDrawsBackground(false);
    scroll.setHasVerticalScroller(height > frame.size.height);
    let doc = canvas(
        mtm,
        rect(
            0.,
            0.,
            scroll
                .contentSize()
                .width
                .min(frame.size.width - if height > frame.size.height { 16. } else { 0. }),
            height.max(frame.size.height),
        ),
    );
    scroll.setDocumentView(Some(&doc));
    parent.addSubview(&scroll);
    doc
}

pub fn fill(parent: &NSView, frame: NSRect, color: &NSColor, radius: f64) {
    let panel = NSBox::initWithFrame(NSBox::alloc(parent.mtm()), frame);
    panel.setBoxType(NSBoxType::Custom);
    panel.setTitlePosition(NSTitlePosition::NoTitle);
    panel.setBorderWidth(0.);
    panel.setCornerRadius(radius);
    panel.setFillColor(color);
    parent.addSubview(&panel);
}

pub fn text(parent: &NSView, frame: NSRect, value: &str, size: f64, bold: bool) -> Id<NSTextField> {
    let s = NSString::from_str(value);
    let t = NSTextField::labelWithString(&s, parent.mtm());
    t.setFrame(frame);
    let font = if bold {
        NSFont::boldSystemFontOfSize(size)
    } else {
        NSFont::systemFontOfSize(size)
    };
    t.setFont(Some(&font));
    t.setUsesSingleLineMode(true);
    t.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    t.setToolTip(Some(&s));
    parent.addSubview(&t);
    t
}

pub fn hint(parent: &NSView, frame: NSRect, value: &str) -> Id<NSTextField> {
    let label = text(parent, frame, value, 12., false);
    label.setTextColor(Some(&NSColor::secondaryLabelColor()));
    label
}

pub fn input(parent: &NSView, frame: NSRect, value: &str, label: &str) -> Id<NSTextField> {
    let field = NSTextField::textFieldWithString(&NSString::from_str(value), parent.mtm());
    field.setFrame(frame);
    field.setToolTip(Some(&NSString::from_str(label)));
    field.setUsesSingleLineMode(true);
    field.setAccessibilityLabel(Some(&NSString::from_str(label)));
    parent.addSubview(&field);
    field
}

pub fn popup(
    parent: &NSView,
    frame: NSRect,
    choices: &[String],
    selected: &str,
    label: &str,
) -> Id<NSPopUpButton> {
    let menu =
        NSPopUpButton::initWithFrame_pullsDown(NSPopUpButton::alloc(parent.mtm()), frame, false);
    for choice in choices {
        menu.addItemWithTitle(&NSString::from_str(choice));
    }
    let value = NSString::from_str(selected);
    if !choices.iter().any(|s| s == selected) {
        menu.addItemWithTitle(&value);
    }
    menu.selectItemWithTitle(&value);
    menu.setToolTip(Some(&NSString::from_str(&format!("{label} · {selected}"))));
    menu.setAccessibilityLabel(Some(&NSString::from_str(label)));
    parent.addSubview(&menu);
    menu
}

pub fn selected(menu: &NSPopUpButton) -> String {
    menu.titleOfSelectedItem()
        .map(|v| v.to_string())
        .unwrap_or_default()
}

impl Delegate {
    pub fn bind(&self, control: &NSControl, action: Action) {
        let mut actions = self.actions().borrow_mut();
        control.setTag(actions.len() as isize);
        actions.push(action);
        // All bound controls pass one NSControl sender to the live application delegate.
        unsafe {
            control.setTarget(Some(self));
            control.setAction(Some(sel!(clicked:)));
        }
    }

    pub fn button(
        &self,
        parent: &NSView,
        frame: NSRect,
        title: &str,
        action: Action,
    ) -> Id<NSButton> {
        let b = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str(title),
                None,
                None,
                self.mtm(),
            )
        };
        b.setFrame(frame);
        let tip = match action {
            Action::Edit => "Изменить профиль, участников и этапы проверки",
            Action::Aliases => "Общие назначения исполнителя, модели и усилия",
            Action::Library => "Создать, изменить или назначить линзу",
            Action::History => "Последние запуски и архивы RevMux",
            Action::Home => "Вернуться назад. Правки профиля останутся в черновике",
            Action::AllAgents => "Вернуть всем участникам назначения профиля. Этапы не изменятся",
            Action::Lenses(_) => "Выбрать направления проверки для этого участника",
            Action::ToggleEvents => "Показать или скрыть краткую историю событий",
            Action::ShowAll => "Снять фильтр архива и показать все доступные запуски",
            Action::Journal => "Открыть живой журнал этого ревью по участникам и этапам",
            Action::LogEnd => "Перейти к последнему сообщению и следить за новыми",
            Action::Artifact(_) => "Открыть файл в TextEdit",
            _ => title,
        };
        b.setToolTip(Some(&NSString::from_str(tip)));
        self.bind(&b, action);
        parent.addSubview(&b);
        b
    }

    pub fn icon(
        &self,
        parent: &NSView,
        frame: NSRect,
        symbol: &str,
        title: &str,
        action: Action,
    ) -> Id<NSButton> {
        let button = self.button(parent, frame, title, action);
        let description = NSString::from_str(title);
        if let Some(image) = NSImage::imageWithSystemSymbolName_accessibilityDescription(
            &NSString::from_str(symbol),
            Some(&description),
        ) {
            button.setImage(Some(&image));
            button.setImagePosition(NSCellImagePosition::ImageOnly);
        }
        button.setBordered(false);
        button.setToolTip(Some(&description));
        button.setAccessibilityLabel(Some(&description));
        button
    }

    pub fn hit(&self, parent: &NSView, frame: NSRect, title: &str, action: Action) -> Id<NSButton> {
        let b = self.button(parent, frame, "", action);
        b.setBordered(false);
        b.setAccessibilityLabel(Some(&NSString::from_str(title)));
        b.setToolTip(Some(&NSString::from_str(title)));
        b
    }

    pub fn back(&self, parent: &NSView, title: &str) {
        let b = self.button(parent, rect(17., 14., 112., 30.), title, Action::Home);
        if title != "Обзор" {
            b.setToolTip(Some(&NSString::from_str(&format!("Назад · {title}"))));
        }
        b.setBordered(false);
        b.setContentTintColor(Some(&NSColor::controlAccentColor()));
        b.setAlignment(NSTextAlignment::Left);
        if let Some(image) = NSImage::imageWithSystemSymbolName_accessibilityDescription(
            &NSString::from_str("chevron.left"),
            None,
        ) {
            b.setImage(Some(&image));
            b.setImagePosition(NSCellImagePosition::ImageLeading);
        }
    }
}

pub fn alert(mtm: MainThreadMarker, title: &str, message: &str) -> Id<NSAlert> {
    let a = NSAlert::new(mtm);
    a.setMessageText(&NSString::from_str(title));
    a.setInformativeText(&NSString::from_str(message));
    a
}

pub fn choose_dir(mtm: MainThreadMarker, title: &str) -> Option<PathBuf> {
    let panel = NSOpenPanel::openPanel(mtm);
    panel.setMessage(Some(&NSString::from_str(title)));
    panel.setCanChooseFiles(false);
    panel.setCanChooseDirectories(true);
    panel.setCanCreateDirectories(false);
    panel.setAllowsMultipleSelection(false);
    panel.setShowsHiddenFiles(true);
    if panel.runModal() != NSModalResponseOK {
        return None;
    }
    Some(PathBuf::from(panel.URL()?.path()?.to_string()))
}

pub struct TextArea {
    pub scroll: Id<NSScrollView>,
    pub view: Id<NSTextView>,
}

impl TextArea {
    pub fn new(mtm: MainThreadMarker, editable: bool, label: &str) -> Self {
        let scroll = NSTextView::scrollableTextView(mtm);
        let view = scroll
            .documentView()
            .unwrap()
            .downcast::<NSTextView>()
            .unwrap();
        view.setRichText(false);
        view.setEditable(editable);
        view.setSelectable(true);
        view.setAllowsUndo(editable);
        view.setContinuousSpellCheckingEnabled(false);
        view.setAutomaticQuoteSubstitutionEnabled(false);
        view.setAutomaticDashSubstitutionEnabled(false);
        view.setAutomaticSpellingCorrectionEnabled(false);
        view.setAutomaticTextReplacementEnabled(false);
        view.setTextContainerInset(NSSize::new(10., 10.));
        view.setFont(Some(&NSFont::monospacedSystemFontOfSize_weight(12., 0.)));
        view.setTextColor(Some(&NSColor::textColor()));
        view.setBackgroundColor(&NSColor::textBackgroundColor());
        view.setAccessibilityLabel(Some(&NSString::from_str(label)));
        scroll.setHasVerticalScroller(true);
        scroll.setAutohidesScrollers(true);
        Self { scroll, view }
    }

    pub fn mount(&self, parent: &NSView, frame: NSRect) {
        self.scroll.setFrame(frame);
        parent.addSubview(&self.scroll);
    }

    pub fn end(&self) {
        self.view
            .scrollRangeToVisible(objc2_foundation::NSRange::new(
                self.view.string().length(),
                0,
            ));
    }
}
