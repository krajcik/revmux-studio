use super::*;
use objc2_foundation::{NSArray, NSMutableAttributedString, NSRange};

fn clock(stamp: &str) -> &str {
    stamp
        .get(11..19)
        .filter(|s| s.as_bytes().get(2) == Some(&b':') && s.as_bytes().get(5) == Some(&b':'))
        .unwrap_or("")
}

fn phase(raw: &str) -> &str {
    match raw {
        "find" => "Поиск",
        "synthesis" => "Синтез",
        "verify" => "Проверка",
        other => other,
    }
}

fn author_name(name: &str) -> String {
    if let Some(group) = name.strip_prefix("verify ") {
        format!("Проверка · {group}")
    } else {
        phase(name).to_string()
    }
}

fn activity(value: &str) -> String {
    let parts = value.split_whitespace().collect::<Vec<_>>();
    let number = |s: &str| s.parse::<u64>().is_ok();
    match parts.as_slice() {
        ["0", "findings"] => return "Замечаний нет".into(),
        [n, "finding" | "findings"] if number(n) => return format!("Замечаний — {n}"),
        ["merging", n, "finding" | "findings"] if number(n) => {
            return format!("Объединяет замечания ({n})");
        }
        [kept, "of", total, "kept", ..] if number(kept) && number(total) => {
            return value.replacen(
                &format!("{kept} of {total} kept"),
                &format!("Подтверждено {kept} из {total}"),
                1,
            );
        }
        ["read_file" | "view_file", file] => return format!("Читает {file}"),
        ["model:", name] => return format!("Модель · {name}"),
        ["reasoning", "effort:", level] => return format!("Усилие · {level}"),
        ["idle", "timeout:", period] => return format!("Ожидание ответа · {period}"),
        _ => {}
    }
    match value {
        "answering" => "Готовит ответ",
        "run_command" => "Выполняет команду",
        "read_file" => "Читает файл",
        "view_file" => "Просматривает файл",
        "list_dir" => "Просматривает каталог",
        "grep_search" => "Ищет в коде",
        "sandbox: read-only" => "Только чтение",
        "timeout" | "timed out" => "Истекло время ожидания",
        "permission denied" => "Нет доступа",
        "rate limit" => "Лимит запросов",
        "executable file not found" => "Исполнитель не найден",
        "returned no findings object" => "Нет результата проверки",
        "exit status" => "Ошибка исполнителя",
        other => other,
    }
    .into()
}

// Contrast pairs for light and dark text backgrounds.
#[derive(Clone, Copy)]
enum Tone {
    Muted,
    Body,
    Blue,
    Indigo,
    Teal,
    Purple,
    Pink,
    Brown,
    Red,
    Orange,
    Green,
}

impl Tone {
    fn color(self, dark: bool) -> Id<NSColor> {
        let (light, night) = match self {
            Self::Muted => (0x565e68, 0xbac2cc),
            Self::Body => (0x202328, 0xebeef2),
            Self::Blue => (0x075dbc, 0x78bbff),
            Self::Indigo => (0x5241bc, 0xada4ff),
            Self::Teal => (0x006f70, 0x53d8cf),
            Self::Purple => (0x8b359e, 0xdf98ff),
            Self::Pink => (0xaf2858, 0xff96bc),
            Self::Brown => (0x805125, 0xf5c78e),
            Self::Red => (0xba271e, 0xff8480),
            Self::Orange => (0x985008, 0xffb767),
            Self::Green => (0x16733e, 0x65d98d),
        };
        let rgb: i32 = if dark { night } else { light };
        let channel = |n: u32| f64::from((rgb >> n) & 255) / 255.;
        NSColor::colorWithSRGBRed_green_blue_alpha(channel(16), channel(8), channel(0), 1.)
    }
}

fn color_of_kind(kind: &str, dark: bool) -> Id<NSColor> {
    match kind {
        "Ошибка" | "Запуск отменён" => Tone::Red,
        "Повтор" => Tone::Orange,
        "Завершён" => Tone::Green,
        "Старт" | "Запуск" | "Этап" | "Результат" | "Итог этапа" => {
            Tone::Blue
        }
        _ => Tone::Muted,
    }
    .color(dark)
}

fn author_color(filters: &[Filter], name: &str, dark: bool) -> Id<NSColor> {
    let colors = [
        Tone::Indigo,
        Tone::Teal,
        Tone::Purple,
        Tone::Pink,
        Tone::Brown,
    ];
    let index = filters
        .iter()
        .filter_map(|f| {
            if let Filter::Agent(s) = f {
                Some(s)
            } else {
                None
            }
        })
        .position(|s| s == name);
    index
        .map_or(Tone::Blue, |i| colors[i % colors.len()])
        .color(dark)
}

// Use attributed text instead of one view per event so selection and copy work across records.
fn span(log: &NSMutableAttributedString, value: &str, font: &NSFont, color: &NSColor) {
    if value.is_empty() {
        return;
    }
    let start = log.length();
    let text = NSString::from_str(value);
    log.replaceCharactersInRange_withString(NSRange::new(start, 0), &text);
    let range = NSRange::new(start, text.length());
    // The keys require NSFont and NSColor respectively; all positions are NSString UTF-16 offsets.
    unsafe {
        log.addAttribute_value_range(NSFontAttributeName, font, range);
        log.addAttribute_value_range(NSForegroundColorAttributeName, color, range);
    }
}

fn para(indent: f64, before: f64, after: f64) -> Id<NSMutableParagraphStyle> {
    let style = NSMutableParagraphStyle::new();
    style.setTabStops(Some(&NSArray::new()));
    style.setDefaultTabInterval(78.);
    style.setFirstLineHeadIndent(indent);
    style.setHeadIndent(78.);
    style.setParagraphSpacingBefore(before);
    style.setParagraphSpacing(after);
    style.setLineSpacing(2.);
    style
}

fn style(log: &NSMutableAttributedString, from: usize, paragraph: &NSParagraphStyle) {
    let range = NSRange::new(from, log.length() - from);
    // NSParagraphStyle is the value required by this AppKit attribute.
    unsafe {
        log.addAttribute_value_range(NSParagraphStyleAttributeName, paragraph, range);
    }
}

pub fn render(entries: &[Entry], filters: &[Filter], dark: bool) -> Id<NSMutableAttributedString> {
    let log = NSMutableAttributedString::new();
    let regular = NSFont::systemFontOfSize(13.);
    let strong = NSFont::boldSystemFontOfSize(13.);
    let time = NSFont::monospacedDigitSystemFontOfSize_weight(11., 0.);
    let code = NSFont::monospacedSystemFontOfSize_weight(12., 0.);
    let small = NSFont::systemFontOfSize(12.);
    let muted = Tone::Muted.color(dark);
    let ink = Tone::Body.color(dark);
    let meta = para(0., 3., 2.);
    let compact = para(0., 1., 5.);
    let heading = para(0., 10., 8.);
    let message = para(78., 0., 7.);
    let section = para(78., 5., 2.);
    let field = para(78., 0., 3.);
    log.beginEditing();
    for entry in entries {
        let from = log.length();
        let kind = entry.kind.as_str();
        let body = entry.body.trim();
        if kind == "Результат" && body.is_empty() {
            continue;
        }
        let author = author_name(&entry.author);
        span(&log, clock(&entry.at), &time, &muted);
        span(&log, "\t", &time, &muted);
        if kind == "Этап" {
            span(
                &log,
                &format!("▸  {author}\n"),
                &NSFont::boldSystemFontOfSize(15.),
                &Tone::Blue.color(dark),
            );
            style(&log, from, &heading);
            continue;
        }
        span(
            &log,
            &author,
            &strong,
            &author_color(filters, &entry.author, dark),
        );
        let label = match kind {
            "Ошибка" => "!  Ошибка",
            "Повтор" => "↻  Повтор",
            "Завершён" => "✓  Завершён",
            "Запуск отменён" => "×  Запуск отменён",
            other => other,
        };
        span(
            &log,
            &format!("    {label}"),
            &small,
            &color_of_kind(kind, dark),
        );
        let compact_body = body.is_empty()
            || (matches!(kind, "Старт" | "Завершён" | "Состояние" | "Действие")
                && !body.contains('\n')
                && body.len() < 100);
        if compact_body && !body.is_empty() {
            span(&log, &format!("   ·   {}", activity(body)), &small, &muted);
        }
        span(&log, "\n", &regular, &ink);
        style(&log, from, if compact_body { &compact } else { &meta });
        if compact_body {
            continue;
        }
        let finding = matches!(kind, "Итог этапа" | "Результат" | "Ответ участника");
        let mut first = true;
        for line in body.lines() {
            let line = line.trim();
            if line.is_empty() {
                first = true;
                continue;
            }
            let start = log.length();
            let key = line.split_once(": ").filter(|(k, _)| {
                matches!(
                    *k,
                    "Файл" | "Важность" | "Вердикт" | "Обоснование" | "Исправление"
                )
            });
            if let Some((key, value)) = key {
                span(&log, &format!("{key}  "), &small, &muted);
                if key == "Важность" {
                    let (severity, tone) = match value {
                        "critical" => ("Критическая", Tone::Red),
                        "major" => ("Высокая", Tone::Orange),
                        "minor" => ("Низкая", Tone::Blue),
                        _ => (value, Tone::Indigo),
                    };
                    span(&log, severity, &strong, &tone.color(dark));
                } else {
                    span(
                        &log,
                        value,
                        if key == "Файл" { &code } else { &regular },
                        &ink,
                    );
                }
            } else if kind == "Действие" || kind == "Состояние" {
                span(&log, &activity(line), &code, &muted);
            } else if matches!(kind, "Ошибка" | "Повтор") {
                span(&log, &activity(line), &regular, &ink);
            } else if line == "[скрыто]" {
                span(&log, line, &small, &muted);
            } else {
                span(
                    &log,
                    line,
                    if finding && first { &strong } else { &regular },
                    &ink,
                );
            }
            span(&log, "\n", &regular, &ink);
            style(
                &log,
                start,
                if finding && first {
                    &section
                } else if finding {
                    &field
                } else {
                    &message
                },
            );
            first = false;
        }
    }
    if log.length() == 0 && entries.is_empty() {
        span(&log, "Пока нет сообщений.", &regular, &muted);
    }
    log.endEditing();
    log
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn concise_labels_keep_unknown_values() {
        assert_eq!(clock("2026-12-12T03:34:20.012+03:00"), "03:34:20");
        assert_eq!(clock("—"), "");
        assert_eq!(author_name("verify src"), "Проверка · src");
        assert_eq!(author_name("роль с пробелом"), "роль с пробелом");
        assert_eq!(activity("проверка файлов"), "проверка файлов");
        assert_eq!(activity("read_file main.rs"), "Читает main.rs");
        assert_eq!(activity("3 of 4 kept"), "Подтверждено 3 из 4");
        assert_eq!(activity("0 findings"), "Замечаний нет");
    }
}
