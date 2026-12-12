use revmux_mac::accounting::Bill;

fn decimal(v: f64, digits: usize) -> String {
    let s = format!("{v:.digits$}");
    if digits > 0 {
        s.trim_end_matches('0')
            .trim_end_matches('.')
            .replace('.', ",")
    } else {
        s
    }
}

pub fn compact(n: f64) -> String {
    scaled(n, false)
}

fn scaled(n: f64, lower_bound: bool) -> String {
    let (d, unit) = if n >= 1e9 {
        (1e9, " млрд")
    } else if n >= 1e6 {
        (1e6, " млн")
    } else if n >= 1e3 {
        (1e3, " тыс.")
    } else {
        (1., "")
    };
    let n = n / d;
    let digits = if n >= 100. {
        0
    } else if n >= 10. {
        1
    } else {
        2
    };
    let scale = 10_f64.powi(digits as i32);
    let value = if lower_bound {
        (n * scale).floor() / scale
    } else {
        n
    };
    format!("{}{unit}", decimal(value, digits))
}

pub fn money(v: f64) -> String {
    if v > 0. && v < 0.01 {
        return "<$0,01".into();
    }
    format!("${v:.2}").replace('.', ",")
}

pub fn tokens(b: &Bill) -> String {
    if b.tokens == 0 {
        return "—".into();
    }
    format!(
        "{}{}",
        if b.incomplete { "≥ " } else { "" },
        scaled(b.tokens as f64, b.incomplete)
    )
}

pub fn price(b: &Bill) -> String {
    if b.priced == 0 {
        return "—".into();
    }
    if b.missing_cost() {
        return if b.low < 0.01 {
            "частично".into()
        } else {
            format!("≥ {}", money((b.low * 100.).floor() / 100.))
        };
    }
    priced_range(b)
}

fn priced_range(b: &Bill) -> String {
    if b.low == b.high || money(b.low) == money(b.high) {
        return money(b.low);
    }
    format!(
        "{}–{}",
        if b.low < 0.01 {
            money(b.low)
        } else {
            money((b.low * 100.).floor() / 100.)
        },
        money((b.high * 100.).ceil() / 100.)
    )
}

pub fn detail(b: &Bill) -> String {
    if b.tokens == 0 {
        return "Счётчиков токенов нет. Стоимость неизвестна.".into();
    }
    let mut lines = vec![format!("Учтено токенов · {}", b.tokens)];
    if b.unattributed > 0 {
        lines.push(format!("Без разбивки по этапам · {}", b.unattributed));
    }
    if b.input != 0 || b.output != 0 {
        lines.push(format!(
            "Ввод · {}   Кеш · {}   Вывод · {}",
            b.input, b.cached, b.output
        ));
        if b.written > 0 {
            lines.push(format!("Запись в кеш · {}", b.written));
        }
    }
    if b.priced > 0 {
        let cost = priced_range(b);
        lines.push(format!("Оценка по тарифам API · {cost}"));
        if b.low != b.high {
            lines.push("Для части токенов известна только сумма. Показаны границы оценки.".into());
        }
    }
    if b.incomplete {
        lines.push("Не все шаги передали счётчики. Показан известный расход.".into());
    }
    if b.priced < b.tokens {
        lines.push(format!("Без тарифа · {} токенов", b.tokens - b.priced));
    }
    lines.join("\n")
}

pub fn elapsed(ms: u64) -> String {
    let n = ms / 1000;
    if n >= 3600 {
        format!("{}:{:02}:{:02}", n / 3600, (n / 60) % 60, n % 60)
    } else {
        format!("{:02}:{:02}", n / 60, n % 60)
    }
}

pub fn time(ms: f64) -> String {
    let secs = (ms / 1000.).round() as u64;
    if secs >= 3600 {
        format!("{} ч {:02} мин", secs / 3600, secs / 60 % 60)
    } else if secs >= 60 {
        format!("{} мин {:02} с", secs / 60, secs % 60)
    } else if ms > 0. && ms < 1000. {
        format!("{} мс", ms.round() as u64)
    } else {
        format!("{secs} с")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use revmux_mac::metrics::Step;
    #[test]
    fn unknown_is_never_free_or_a_zero_duration() {
        let mut b = Bill::default();
        assert_eq!(price(&b), "—");
        assert_eq!(tokens(&b), "—");
        b.add(
            Step {
                tokens: Some(1_000_000),
                model: "gemini-4-neon".into(),
                ..Step::default()
            }
            .bill(),
        );
        assert_eq!(price(&b), "$0,15–$15,00");
        assert_eq!(tokens(&b), "1 млн");
        b.incomplete = true;
        assert_eq!(price(&b), "≥ $0,15");
        b.tokens = 200_739_873;
        assert_eq!(tokens(&b), "≥ 200 млн");
        assert!(detail(&b).contains("Не все шаги"));
        assert_eq!(elapsed(3_661_000), "1:01:01");
        assert_eq!(time(59_790.), "1 мин 00 с");
    }
}
