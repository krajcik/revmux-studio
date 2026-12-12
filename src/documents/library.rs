use super::*;

pub(super) fn copy_name(
    mtm: MainThreadMarker,
    original: &str,
    message: &str,
    accept: &str,
) -> Option<String> {
    let dialog = alert(mtm, "Копия документа", message);
    let field =
        NSTextField::textFieldWithString(&NSString::from_str(&format!("{original}-copy")), mtm);
    field.setFrame(rect(0., 0., 300., 25.));
    field.setAccessibilityLabel(Some(ns_string!("Имя копии без расширения")));
    dialog.setAccessoryView(Some(&field));
    dialog.window().setInitialFirstResponder(Some(&field));
    dialog.addButtonWithTitle(&NSString::from_str(accept));
    dialog.addButtonWithTitle(ns_string!("Отмена"));
    (dialog.runModal() == NSAlertFirstButtonReturn)
        .then(|| field.stringValue().to_string().trim().into())
}

impl Documents {
    pub fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    pub fn lens_name(&self, index: usize) -> Option<String> {
        self.catalog().lenses.get(index).cloned()
    }

    pub fn back(&mut self, mtm: MainThreadMarker) -> bool {
        if !self.can_leave(mtm) {
            return false;
        }
        if self.screen != Screen::Lens {
            return true;
        }
        self.screen = Screen::Library;
        self.descriptions.clear();
        self.doc = None;
        self.status = None;
        self.field = None;
        self.error = false;
        self.message.clear();
        false
    }

    pub(super) fn new_lens(&mut self, mtm: MainThreadMarker) -> Result<(), String> {
        let dialog = alert(
            mtm,
            "Новая линза",
            "Введите имя без расширения и краткое описание. Текст инструкции вы добавите в редакторе.",
        );
        let form = canvas(mtm, rect(0., 0., 340., 108.));
        text(&form, rect(0., 0., 340., 18.), "Имя", 12., false);
        let name = input(&form, rect(0., 19., 340., 23.), "", "Имя линзы");
        text(&form, rect(0., 54., 340., 18.), "Описание", 12., false);
        let description = input(
            &form,
            rect(0., 74., 340., 23.),
            "",
            "Краткое описание линзы",
        );
        dialog.setAccessoryView(Some(&form));
        dialog.window().setInitialFirstResponder(Some(&name));
        dialog.addButtonWithTitle(ns_string!("Продолжить"));
        dialog.addButtonWithTitle(ns_string!("Отмена"));
        if dialog.runModal() != NSAlertFirstButtonReturn {
            return Ok(());
        }
        let doc = Prompt::new_lens(
            name.stringValue().to_string().trim(),
            description.stringValue().to_string().trim(),
        )?;
        self.catalog.check_new_name(Kind::Lens, &doc.name)?;
        self.replace(mtm, doc);
        self.view
            .view
            .setSelectedRange(NSRange::new(self.view.view.string().length(), 0));
        self.view.end();
        self.screen = Screen::Lens;
        self.message = "Введите текст под заголовком YAML и нажмите «Сохранить».".into();
        Ok(())
    }

    pub(super) fn open_lens(
        &mut self,
        mtm: MainThreadMarker,
        index: usize,
        copy: bool,
    ) -> Result<(), String> {
        let name = self.lens_name(index).ok_or("Выберите линзу.")?;
        let copy = if copy {
            let Some(chosen) = copy_name(
                mtm,
                &name,
                "Введите имя без расширения. Копия откроется в редакторе.",
                "Продолжить",
            ) else {
                return Ok(());
            };
            self.catalog.check_new_name(Kind::Lens, &chosen)?;
            Some(chosen)
        } else {
            None
        };
        let catalog = self.catalog.clone();
        self.error = false;
        self.message = "Читаю линзу…".into();
        self.job = Some(thread::spawn(move || {
            let doc = catalog.prompt(Kind::Lens, &name)?;
            Ok(match copy {
                Some(name) => ResultView::CopyDraft(doc, name),
                None => ResultView::Opened(doc),
            })
        }));
        Ok(())
    }

    pub(super) fn draw_library(
        &mut self,
        root: &NSView,
        d: &Delegate,
        w: f64,
        h: f64,
    ) -> Id<NSView> {
        let reload = self.screen == Screen::ReloadLibrary;
        if !reload
            && self.descriptions.is_empty()
            && !self.catalog.lenses.is_empty()
            && self.job.is_none()
        {
            let catalog = self.catalog.clone();
            self.job = Some(thread::spawn(move || {
                Ok(ResultView::Descriptions(
                    catalog
                        .lenses
                        .iter()
                        .map(|name| match catalog.lens_description(name) {
                            Ok(value) if value.is_empty() => "Без описания".into(),
                            Ok(value) => value,
                            Err(_) => "Не удалось прочитать описание".into(),
                        })
                        .collect(),
                ))
            }));
        }
        let idle = self.job.is_none();
        d.back(root, "Обзор");
        text(root, rect(136., 15., w - 310., 29.), "Линзы", 20., true);
        let new = d.button(
            root,
            rect(w - 151., 13., 130., 32.),
            if reload {
                "Обновить"
            } else {
                "Новая линза"
            },
            Action::Document(if reload {
                Cmd::ReloadLenses
            } else {
                Cmd::NewLens
            }),
        );
        new.setEnabled(idle);
        new.setToolTip(Some(if reload {
            ns_string!("Перечитать каталог после записи файла")
        } else {
            ns_string!("Создать инструкцию в выбранном слое")
        }));
        let layer = if self.target.project.is_some() {
            "Настройки проекта"
        } else {
            "Личные настройки"
        };
        let status = if self.message.is_empty() {
            layer.to_owned()
        } else {
            format!("{layer} · {}", self.message)
        };
        let label = hint(root, rect(23., 53., w - 46., 20.), &status);
        if self.error {
            label.setTextColor(Some(&NSColor::systemRedColor()));
        }
        let names = if reload {
            &[][..]
        } else {
            self.catalog.lenses.as_slice()
        };
        let mut rows: Vec<_> = names.iter().enumerate().collect();
        // Keep the lens just saved visible at the start of the list.
        if let Some(index) = rows.iter().position(|(_, name)| **name == self.name) {
            rows[..=index].rotate_right(1);
        }
        let row_height = 70.;
        let list = scroll(
            root,
            rect(16., 82., w - 32., h - 95.),
            row_height * rows.len() as f64,
        );
        let width = list.frame().size.width;
        for (row, (index, name)) in rows.into_iter().enumerate() {
            let y = row as f64 * row_height;
            text(&list, rect(6., y + 7., width - 328., 23.), name, 15., true);
            hint(
                &list,
                rect(6., y + 38., width - 12., 20.),
                self.descriptions
                    .get(index)
                    .map_or("Загружаю описание…", String::as_str),
            );
            for (right, button_width, title, cmd, tip) in [
                (
                    315.,
                    98.,
                    "Изменить",
                    Cmd::EditLens(index),
                    "Открыть текст и поля линзы",
                ),
                (
                    211.,
                    82.,
                    "Копия",
                    Cmd::CopyLens(index),
                    "Открыть копию под новым именем",
                ),
                (
                    123.,
                    115.,
                    "Назначить…",
                    Cmd::Assign(index),
                    "Выбрать профиль и модель или алиас для линзы",
                ),
            ] {
                let b = d.button(
                    &list,
                    rect(width - right, y + 1., button_width, 30.),
                    title,
                    Action::Document(cmd),
                );
                b.setEnabled(idle);
                b.setAccessibilityLabel(Some(&NSString::from_str(&format!("{title} · {name}"))));
                b.setToolTip(Some(&NSString::from_str(tip)));
            }
        }
        list
    }
}
